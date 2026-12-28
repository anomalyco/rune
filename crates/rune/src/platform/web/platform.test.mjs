import assert from 'node:assert/strict';
import test from 'node:test';

class FakeElement {
    constructor(tagName) {
        this.tagName = tagName.toUpperCase();
        this.style = {
            cssText: '', width: '', height: '', left: '', top: '', cursor: '',
            removeProperty(name) { if (name === 'cursor') this.cursor = ''; },
        };
        this.attributes = new Map();
        this.children = [];
        this.parentElement = null;
        this.offsetHeight = 0;
    }

    get previousElementSibling() {
        if (!this.parentElement) return null;
        const i = this.parentElement.children.indexOf(this);
        return i > 0 ? this.parentElement.children[i - 1] : null;
    }

    setAttribute(name, value) { this.attributes.set(name, String(value)); }
    hasAttribute(name) { return this.attributes.has(name); }
    getAttribute(name) { return this.attributes.get(name) ?? null; }

    append(...nodes) {
        for (const node of nodes) {
            node.parentElement = this;
            this.children.push(node);
        }
    }

    insertBefore(node, before) {
        node.parentElement = this;
        const i = before ? this.children.indexOf(before) : -1;
        if (i >= 0) this.children.splice(i, 0, node);
        else this.children.push(node);
        return node;
    }

    remove() {
        if (!this.parentElement) return;
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
    }
}

class FakeEventTarget {
    constructor() { this.listeners = new Map(); }

    addEventListener(name, handler) {
        let list = this.listeners.get(name);
        if (!list) { list = []; this.listeners.set(name, list); }
        list.push(handler);
    }

    removeEventListener(name, handler) {
        const list = this.listeners.get(name);
        if (!list) return;
        const i = list.indexOf(handler);
        if (i >= 0) list.splice(i, 1);
    }

    dispatchEvent(event) {
        for (const handler of [...(this.listeners.get(event.type) ?? [])]) handler(event);
    }
}

const inlineComputedStyles = new WeakMap();

function installDom({ width = 390, height = 844, offsetLeft = 0, offsetTop = 0, rootFontSize = '16px' } = {}) {
    const body = new FakeElement('body');
    const documentElement = new FakeElement('html');
    const doc = Object.assign(new FakeEventTarget(), {
        body,
        documentElement,
        hidden: false,
        hasFocus: () => true,
        createElement: tag => new FakeElement(tag),
    });
    const visualViewport = Object.assign(new FakeEventTarget(), { width, height, offsetLeft, offsetTop });
    const win = Object.assign(new FakeEventTarget(), {
        visualViewport,
        devicePixelRatio: 1,
    });
    const makeMedia = () => Object.assign(new FakeEventTarget(), { matches: false });
    const observers = [];
    class FakeResizeObserver {
        constructor(cb) {
            this.cb = cb;
            this.targets = new Set();
            this.disconnected = false;
            observers.push(this);
        }
        observe(target) { this.targets.add(target); }
        disconnect() { this.disconnected = true; this.targets.clear(); }
        trigger() { if (!this.disconnected) this.cb(); }
    }
    const rootStyle = { fontSize: rootFontSize };

    Object.defineProperty(globalThis, 'document', { value: doc, configurable: true });
    Object.defineProperty(globalThis, 'window', { value: win, configurable: true });
    Object.defineProperty(globalThis, 'innerWidth', { value: width, configurable: true });
    Object.defineProperty(globalThis, 'innerHeight', { value: height, configurable: true });
    Object.defineProperty(globalThis, 'matchMedia', { value: makeMedia, configurable: true });
    Object.defineProperty(globalThis, 'ResizeObserver', { value: FakeResizeObserver, configurable: true });
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: el => (el === documentElement
            ? rootStyle
            : (inlineComputedStyles.get(el) ?? { paddingTop: '0', paddingRight: '0', paddingBottom: '0', paddingLeft: '0' })),
        configurable: true,
    });
    return { doc, win, body, documentElement, visualViewport, observers, rootStyle };
}

const platform = await import('./platform.js');

function makeCpuCanvas(doc) {
    const cpu = doc.createElement('canvas');
    cpu.setAttribute('aria-hidden', 'true');
    cpu.setAttribute('data-rune-cpu', '');
    cpu.style.width = '100%';
    cpu.style.height = '100%';
    cpu.style.left = '0';
    cpu.style.top = '0';
    return cpu;
}

test('viewport keeps GPU and CPU canvases at layout-viewport CSS bounds while reporting visualViewport band', async () => {
    const { doc, body, visualViewport } = installDom({ width: 390, height: 699 });
    const over = doc.createElement('canvas');
    over.style.width = '100%';
    over.style.height = '100%';
    over.style.left = '0';
    over.style.top = '0';
    body.append(over);
    const cpu = makeCpuCanvas(doc);
    body.insertBefore(cpu, over);

    const events = [];
    const dispose = platform.viewport(over, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();

    assert.equal(over.style.width, '100%');
    assert.equal(over.style.height, '100%');
    assert.equal(cpu.style.width, '100%');
    assert.equal(cpu.style.height, '100%');
    assert.equal(events.length, 1);
    assert.equal(events[0].kind, 'init');
    assert.deepEqual(events[0].visual, [0, 699, 699]);

    // Keyboard presentation on iOS Safari shrinks visualViewport (699 -> 389 -> 362) while leaving
    // the layout viewport untouched: neither canvas CSS box may shrink or shift.
    events.length = 0;
    visualViewport.height = 389;
    visualViewport.dispatchEvent({ type: 'resize' });
    visualViewport.height = 362;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.equal(over.style.width, '100%');
    assert.equal(over.style.height, '100%');
    assert.equal(cpu.style.width, '100%');
    assert.equal(cpu.style.height, '100%');
    assert.deepEqual(events.map(e => e.visual), [[0, 389, 699], [0, 362, 699]]);

    events.length = 0;
    visualViewport.offsetLeft = 12;
    visualViewport.offsetTop = 24;
    visualViewport.dispatchEvent({ type: 'scroll' });
    assert.equal(over.style.left, '0');
    assert.equal(over.style.top, '0');
    assert.equal(cpu.style.left, '0');
    assert.equal(cpu.style.top, '0');
    assert.deepEqual(events.map(e => e.visual), [[24, 386, 699]]);

    // Pinch-zoom (scale > 1.01) appends `scale` as a 4th element so Rust distinguishes pure
    // pinch-zoom from an open virtual keyboard under accessibility pinch-zoom.
    events.length = 0;
    visualViewport.scale = 2;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.map(e => e.visual), [[24, 386, 699, 2]]);

    // Accessibility 2x pinch-zoom with an open 337px keyboard (height = 362 / 2 = 181) across pans.
    events.length = 0;
    visualViewport.offsetTop = 0;
    visualViewport.height = 181;
    visualViewport.dispatchEvent({ type: 'resize' });
    visualViewport.offsetTop = 350;
    visualViewport.dispatchEvent({ type: 'scroll' });
    assert.deepEqual(events.map(e => e.visual), [[0, 181, 699, 2], [350, 531, 699, 2]]);

    // Bottom rubber-band overscroll under 2x pinch-zoom (top + vh > layoutH): keep `top + vh` unclamped
    // so Rust computes exact `vh * scale = 349.5 * 2 = 699` instead of falsely seeing a keyboard.
    events.length = 0;
    visualViewport.offsetTop = 400;
    visualViewport.height = 349.5;
    visualViewport.dispatchEvent({ type: 'scroll' });
    assert.deepEqual(events.map(e => e.visual), [[400, 749.5, 699, 2]]);

    // Boundary check: scale <= 1.01 reports 3-element unzoomed band; scale > 1.01 includes scale.
    events.length = 0;
    visualViewport.offsetTop = 24;
    visualViewport.height = 362;
    visualViewport.scale = 1.01;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.map(e => e.visual), [[24, 386, 699]]);

    events.length = 0;
    visualViewport.scale = 1.02;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.map(e => e.visual), [[24, 386, 699, 1.02]]);

    // Unzoomed stuck pan after flicking the keyboard down (offsetTop = 337, height = 699) emits
    // unclamped [337, 1036, 699] so Rust distinguishes it from an open keyboard at [337, 699, 699],
    // while negative top rubber-band overscroll preserves signed offsetTop [-40, 659, 699].
    events.length = 0;
    visualViewport.scale = 1;
    visualViewport.offsetTop = 337;
    visualViewport.height = 362;
    visualViewport.dispatchEvent({ type: 'resize' });
    visualViewport.height = 699;
    visualViewport.dispatchEvent({ type: 'resize' });
    visualViewport.offsetTop = -40;
    visualViewport.dispatchEvent({ type: 'scroll' });
    assert.deepEqual(events.map(e => e.visual), [
        [337, 699, 699],
        [337, 1036, 699],
        [-40, 659, 699],
    ]);

    // Unzoomed retraction restores full layout height band.
    events.length = 0;
    visualViewport.scale = 1;
    visualViewport.offsetTop = 0;
    visualViewport.height = 699;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.map(e => e.visual), [[0, 699, 699]]);

    dispose();
});

test('viewport reports null visual band for embedded canvases and leaves unrelated siblings untouched', async () => {
    const { doc, body, visualViewport } = installDom({ width: 390, height: 844 });
    const embedded = doc.createElement('canvas');
    embedded.style.height = '100%';
    const cpu = makeCpuCanvas(doc);
    body.append(cpu, embedded);
    const events = [];
    const disposeEmbedded = platform.viewport(embedded, msg => events.push(JSON.parse(msg)), true);
    await Promise.resolve();
    events.length = 0;
    visualViewport.height = 400;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.equal(embedded.style.height, '100%');
    assert.equal(cpu.style.height, '100%');
    assert.deepEqual(events.map(e => e.visual), [null]);
    disposeEmbedded();
});

test('viewport reports root font-size textScale in init and emits text_scale on ResizeObserver changes', async () => {
    const { doc, body, observers, rootStyle } = installDom({ rootFontSize: '20px' });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();

    assert.equal(events.length, 1);
    assert.equal(events[0].kind, 'init');
    assert.equal(events[0].textScale, 1.25);

    // Find the observer watching the 10rem text-scale probe.
    const textObserver = observers.find(o => [...o.targets].some(t => t.style.cssText.includes('10rem')));
    assert.ok(textObserver, 'viewport must observe a 10rem text-scale probe');

    // Unchanged root font-size does not emit duplicate text_scale events.
    events.length = 0;
    textObserver.trigger();
    assert.equal(events.length, 0);

    // Raising root font-size to 24px emits scale 1.5.
    rootStyle.fontSize = '24px';
    textObserver.trigger();
    assert.deepEqual(events, [{ kind: 'text_scale', scale: 1.5 }]);

    // Repeating with the same 24px emits nothing.
    events.length = 0;
    textObserver.trigger();
    assert.equal(events.length, 0);

    // After dispose, the observer disconnects and stops emitting.
    dispose();
    rootStyle.fontSize = '16px';
    textObserver.trigger();
    assert.equal(events.length, 0);
});

test('preferredLanguages reads navigator.languages with navigator.language fallback and languagechange forwards updates', async () => {
    const origNav = globalThis.navigator;
    try {
        Object.defineProperty(globalThis, 'navigator', {
            value: { languages: ['ar-EG', '  ', 'en-US'], language: 'en-US' },
            configurable: true,
        });
        assert.deepEqual(platform.preferredLanguages(), ['ar-EG', 'en-US']);

        Object.defineProperty(globalThis, 'navigator', {
            value: { languages: [], language: 'he-IL' },
            configurable: true,
        });
        assert.deepEqual(platform.preferredLanguages(), ['he-IL']);

        Object.defineProperty(globalThis, 'navigator', { value: undefined, configurable: true });
        assert.deepEqual(platform.preferredLanguages(), []);

        // viewport does not eagerly emit languages on mount, only when languagechange fires.
        Object.defineProperty(globalThis, 'navigator', {
            value: { languages: ['fr-FR', 'en-US'], language: 'fr-FR' },
            configurable: true,
        });
        const { doc, win, body } = installDom();
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const events = [];
        const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
        await Promise.resolve();
        assert.equal(events.some(e => e.kind === 'languages'), false, 'mount must not eagerly query languages');

        win.dispatchEvent({ type: 'languagechange' });
        assert.deepEqual(events.filter(e => e.kind === 'languages'), [{ kind: 'languages', languages: ['fr-FR', 'en-US'] }]);
        const hcEvents = events.filter(e => e.kind === 'hour_cycle');
        assert.equal(hcEvents.length, 1);
        assert.match(hcEvents[0].hourCycle, /^h(11|12|23|24)$/);

        // After dispose, languagechange stops firing.
        events.length = 0;
        dispose();
        win.dispatchEvent({ type: 'languagechange' });
        assert.equal(events.length, 0);
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
    }
});

test('systemHourCycle reads Intl.DateTimeFormat resolvedOptions hourCycle and hour12 fallback', () => {
    const origIntl = globalThis.Intl;
    try {
        for (const hc of ['h23', 'h24', 'h11', 'h12']) {
            let receivedOpts = null;
            globalThis.Intl = {
                DateTimeFormat: function (_locales, opts) {
                    receivedOpts = opts;
                    return { resolvedOptions: () => ({ hourCycle: hc }) };
                },
            };
            assert.equal(platform.systemHourCycle(), hc);
            assert.deepEqual(receivedOpts, { hour: 'numeric' });
        }
        globalThis.Intl = {
            DateTimeFormat: function () {
                return { resolvedOptions: () => ({ hour12: true }) };
            },
        };
        assert.equal(platform.systemHourCycle(), 'h12');
        globalThis.Intl = {
            DateTimeFormat: function () {
                return { resolvedOptions: () => ({ hour12: false }) };
            },
        };
        assert.equal(platform.systemHourCycle(), 'h23');
    } finally {
        globalThis.Intl = origIntl;
    }
});

test('unseeded viewports each receive their first languagechange hour_cycle transition and dedupe repeats per runtime', async () => {
    const origIntl = globalThis.Intl;
    const origNav = globalThis.navigator;
    let currentHourCycle = 'h12';
    try {
        globalThis.Intl = {
            DateTimeFormat: function () {
                return { resolvedOptions: () => ({ hourCycle: currentHourCycle }) };
            },
        };
        Object.defineProperty(globalThis, 'navigator', {
            value: { languages: ['en-US'], language: 'en-US' },
            configurable: true,
        });

        // Pre-querying systemHourCycle() must not prevent unseeded viewports from receiving their
        // first languagechange hour_cycle event.
        assert.equal(platform.systemHourCycle(), 'h12');

        const { doc, win, body } = installDom();
        const canvasA = doc.createElement('canvas');
        const canvasB = doc.createElement('canvas');
        body.append(canvasA, canvasB);
        const eventsA = [];
        const eventsB = [];
        const disposeA = platform.viewport(canvasA, msg => eventsA.push(JSON.parse(msg)), false);
        const disposeB = platform.viewport(canvasB, msg => eventsB.push(JSON.parse(msg)), true);
        await Promise.resolve();

        assert.equal(eventsA.some(e => e.kind === 'hour_cycle'), false, 'mount leaves viewport A unseeded');
        assert.equal(eventsB.some(e => e.kind === 'hour_cycle'), false, 'mount leaves viewport B unseeded');

        // First languagechange delivers hour_cycle to both unseeded runtimes even if the value
        // matches an earlier systemHourCycle() read.
        eventsA.length = 0;
        eventsB.length = 0;
        win.dispatchEvent({ type: 'languagechange' });
        assert.deepEqual(eventsA.filter(e => e.kind === 'hour_cycle'), [{ kind: 'hour_cycle', hourCycle: 'h12' }]);
        assert.deepEqual(eventsB.filter(e => e.kind === 'hour_cycle'), [{ kind: 'hour_cycle', hourCycle: 'h12' }]);

        // Repeated languagechange with the same hourCycle does not emit duplicate hour_cycle events.
        eventsA.length = 0;
        eventsB.length = 0;
        win.dispatchEvent({ type: 'languagechange' });
        assert.deepEqual(eventsA.filter(e => e.kind === 'hour_cycle'), []);
        assert.deepEqual(eventsB.filter(e => e.kind === 'hour_cycle'), []);

        // Transitioning to h23 delivers the update to every live viewport.
        currentHourCycle = 'h23';
        win.dispatchEvent({ type: 'languagechange' });
        assert.deepEqual(eventsA.filter(e => e.kind === 'hour_cycle'), [{ kind: 'hour_cycle', hourCycle: 'h23' }]);
        assert.deepEqual(eventsB.filter(e => e.kind === 'hour_cycle'), [{ kind: 'hour_cycle', hourCycle: 'h23' }]);

        // Disposing viewport A stops its updates while viewport B still receives new transitions.
        eventsA.length = 0;
        eventsB.length = 0;
        disposeA();
        currentHourCycle = 'h11';
        win.dispatchEvent({ type: 'languagechange' });
        assert.deepEqual(eventsA, []);
        assert.deepEqual(eventsB.filter(e => e.kind === 'hour_cycle'), [{ kind: 'hour_cycle', hourCycle: 'h11' }]);
        disposeB();
    } finally {
        globalThis.Intl = origIntl;
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
    }
});

async function decodeTestPng(png) {
    // Verify PNG signature, parse IHDR/sRGB/IDAT/IEND chunks and CRCs, inflate IDAT, unfilter Sub rows.
    assert.deepEqual(png.slice(0, 8), new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    const dv = new DataView(png.buffer, png.byteOffset, png.byteLength);
    let pos = 8, width = 0, height = 0, hasSrgb = false, hasIend = false;
    const idatChunks = [];
    while (pos < png.byteLength) {
        const len = dv.getUint32(pos);
        const type = String.fromCharCode(png[pos + 4], png[pos + 5], png[pos + 6], png[pos + 7]);
        const data = png.subarray(pos + 8, pos + 8 + len);
        if (type === 'IHDR') { width = dv.getUint32(pos + 8); height = dv.getUint32(pos + 12); }
        else if (type === 'sRGB') { hasSrgb = data.length === 1 && data[0] === 0; }
        else if (type === 'IDAT') { idatChunks.push(data); }
        else if (type === 'IEND') { hasIend = true; }
        pos += 12 + len;
    }
    assert.ok(hasSrgb && hasIend, 'PNG must contain sRGB and IEND chunks');
    const ds = new DecompressionStream('deflate');
    const w = ds.writable.getWriter();
    for (const c of idatChunks) w.write(c);
    w.close();
    const inflated = new Uint8Array(await new Response(ds.readable).arrayBuffer());
    const rowBytes = width * 4;
    assert.equal(inflated.byteLength, height * (rowBytes + 1));
    const rgba = new Uint8Array(height * rowBytes);
    for (let y = 0; y < height; y++) {
        const filter = inflated[y * (rowBytes + 1)];
        assert.ok(filter === 0 || filter === 1);
        for (let i = 0; i < rowBytes; i++) {
            const raw = inflated[y * (rowBytes + 1) + 1 + i];
            const left = (filter === 1 && i >= 4) ? rgba[y * rowBytes + i - 4] : 0;
            rgba[y * rowBytes + i] = (raw + left) & 0xff;
        }
    }
    return { width, height, rgba };
}

test('encodePngAsync produces valid bit-exact PNG for straight and linear-premultiplied RGBA and enforces maxBytes', async () => {
    // Straight RGBA with opaque, translucent, and transparent pixels round-trips bit-exactly.
    const straight = new Uint8Array([
        255, 0, 0, 255, 10, 200, 30, 77,
        1, 2, 3, 0, 128, 64, 32, 255,
    ]);
    const res = await platform.encodePngAsync(2, 2, straight, false, 1024 * 1024);
    assert.ok(res.png instanceof Uint8Array);
    const dec = await decodeTestPng(res.png);
    assert.equal(dec.width, 2);
    assert.equal(dec.height, 2);
    assert.deepEqual(dec.rgba, straight);

    // Premultiplied mip 0: opaque stays exact, alpha==0 zeroes RGB, translucent un-premultiplies in linear light.
    const premul = new Uint8Array([
        200, 100, 50, 255, 99, 88, 77, 0,
        188, 0, 0, 128, 0, 0, 0, 255,
    ]);
    const res2 = await platform.encodePngAsync(2, 2, premul, true, 1024 * 1024);
    const dec2 = await decodeTestPng(res2.png);
    assert.deepEqual(dec2.rgba.slice(0, 4), new Uint8Array([200, 100, 50, 255]));
    assert.deepEqual(dec2.rgba.slice(4, 8), new Uint8Array([0, 0, 0, 0]));
    assert.ok(Math.abs(dec2.rgba[8] - 255) <= 1 && dec2.rgba[11] === 128, `unpremul half-alpha red: ${dec2.rgba.slice(8, 12)}`);

    // Size cap enforcement returns too_large.
    const tinyCap = await platform.encodePngAsync(2, 2, straight, false, 64);
    assert.equal(tinyCap.code, 'too_large');
    assert.equal(tinyCap.png, undefined);
});

test('writeClipboardImage creates ClipboardItem with Promise<Blob> synchronously, encodes off-turn, and enforces supersede and errors', async () => {
    const origNav = globalThis.navigator;
    const origCI = globalThis.ClipboardItem;
    const origCS = globalThis.CompressionStream;
    try {
        let writtenItems = null;
        let extractCalled = false;
        class FakeClipboardItem {
            constructor(forms) { this.forms = forms; }
        }
        Object.defineProperty(globalThis, 'ClipboardItem', { value: FakeClipboardItem, configurable: true });
        Object.defineProperty(globalThis, 'navigator', {
            value: {
                clipboard: {
                    async write(items) {
                        writtenItems = items;
                        const blob = await items[0].forms['image/png'];
                        return blob;
                    },
                },
            },
            configurable: true,
        });

        const pixels = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255]);
        const promise = platform.writeClipboardImage(
            (wantRaw) => {
                extractCalled = true;
                assert.equal(wantRaw, true);
                return { width: 2, height: 1, bytes: pixels, premul: false };
            },
            () => true,
            32 * 1024 * 1024,
        );
        // Clipboard.write and ClipboardItem must have been called synchronously inside the gesture,
        // BEFORE extract() runs on a later turn.
        assert.equal(extractCalled, false, 'extract must not run synchronously on the input turn');
        assert.equal(writtenItems?.length, 1);
        assert.ok(writtenItems[0].forms['image/png'] instanceof Promise);

        const blob = await promise;
        assert.equal(extractCalled, true);
        assert.equal(blob.type, 'image/png');
        const dec = await decodeTestPng(new Uint8Array(await blob.arrayBuffer()));
        assert.deepEqual(dec.rgba, pixels);

        // Post-encode supersession rejects without resolving the blob.
        await assert.rejects(
            platform.writeClipboardImage(
                () => ({ width: 2, height: 1, bytes: pixels, premul: false }),
                () => false,
                32 * 1024 * 1024,
            ),
            /superseded/,
        );

        // Too-large PNG routes code to checkOutcome and rejects.
        const seenCodes = [];
        await assert.rejects(
            platform.writeClipboardImage(
                () => ({ width: 2, height: 1, bytes: pixels, premul: false }),
                (code) => { seenCodes.push(code); return false; },
                32,
            ),
            /size limits/,
        );
        assert.deepEqual(seenCodes, ['too_large']);

        // Legacy fallback when CompressionStream is absent asks extract(false) for pre-encoded PNG.
        Object.defineProperty(globalThis, 'CompressionStream', { value: undefined, configurable: true });
        const legacyPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]);
        const legacyBlob = await platform.writeClipboardImage(
            (wantRaw) => { assert.equal(wantRaw, false); return { png: legacyPng }; },
            () => true,
            32 * 1024 * 1024,
        );
        assert.deepEqual(new Uint8Array(await legacyBlob.arrayBuffer()), legacyPng);
        Object.defineProperty(globalThis, 'CompressionStream', { value: origCS, configurable: true });

        // Browser clipboard rejection (e.g. outside user gesture) propagates and cancels the
        // deferred timer so neither extract nor checkOutcome runs after settlement.
        Object.defineProperty(globalThis, 'navigator', {
            value: { clipboard: { write: () => Promise.reject(new Error('NotAllowedError')) } },
            configurable: true,
        });
        let calledAfterReject = false;
        await assert.rejects(
            platform.writeClipboardImage(
                () => { calledAfterReject = true; return { width: 2, height: 1, bytes: pixels, premul: false }; },
                () => { calledAfterReject = true; return true; },
                32 * 1024 * 1024,
            ),
            /NotAllowedError/,
        );
        await new Promise((r) => setTimeout(r, 20));
        assert.equal(calledAfterReject, false, 'deferred encode callbacks must not run after write rejects');
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        Object.defineProperty(globalThis, 'ClipboardItem', { value: origCI, configurable: true });
        Object.defineProperty(globalThis, 'CompressionStream', { value: origCS, configurable: true });
    }
});

test('setCursor applies CSS cursor keywords for one-way resize, alias, copy, wait, and all-scroll and clears on empty', () => {
    const { doc } = installDom();
    const canvas = doc.createElement('canvas');
    for (const css of ['n-resize', 'e-resize', 's-resize', 'w-resize', 'alias', 'copy', 'wait', 'all-scroll']) {
        platform.setCursor(canvas, css);
        assert.equal(canvas.style.cursor, css);
    }
    platform.setCursor(canvas, '');
    assert.equal(canvas.style.cursor, '');
});

test('setCursor prefers image-set, falls back to -webkit-image-set on Safari and plain url() on Firefox', () => {
    const makeCanvas = (accept) => {
        let cur = '';
        return {
            style: {
                get cursor() { return cur; },
                set cursor(v) { if (accept(v)) cur = v; },
                removeProperty(name) { if (name === 'cursor') cur = ''; },
            },
        };
    };
    const imgCss = 'image-set(url("blob:https://example.com/cur(1)") 2x) 4 8, auto';

    // Chrome: accepts unprefixed image-set() directly.
    const chrome = makeCanvas(v => v.startsWith('image-set(') || v === 'pointer');
    chrome.style.cursor = 'pointer';
    platform.setCursor(chrome, imgCss);
    assert.equal(chrome.style.cursor, imgCss);

    // Safari: rejects unprefixed image-set(), accepts -webkit-image-set(), even after a prior cursor.
    const safari = makeCanvas(v => v.startsWith('-webkit-image-set(') || v === 'pointer');
    safari.style.cursor = 'pointer';
    platform.setCursor(safari, imgCss);
    assert.equal(safari.style.cursor, `-webkit-${imgCss}`);

    // Firefox: rejects both image-set() and -webkit-image-set(), accepts plain url() fallback.
    const firefox = makeCanvas(v => v.startsWith('url(') || v === 'pointer');
    firefox.style.cursor = 'pointer';
    platform.setCursor(firefox, imgCss);
    assert.equal(firefox.style.cursor, 'url("blob:https://example.com/cur(1)") 4 8, auto');
});

test('viewport watchDpr falls back to -webkit-device-pixel-ratio when resolution dppx does not match', async () => {
    const { doc, win, body } = installDom({ width: 390, height: 844 });
    win.devicePixelRatio = 2;
    const queries = new Map();
    Object.defineProperty(globalThis, 'matchMedia', {
        value: (query) => {
            const target = Object.assign(new FakeEventTarget(), {
                matches: query === `(-webkit-device-pixel-ratio: ${win.devicePixelRatio})`,
            });
            queries.set(query, target);
            return target;
        },
        configurable: true,
    });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();
    events.length = 0;

    const first = queries.get('(-webkit-device-pixel-ratio: 2)');
    assert.ok(first, 'must query -webkit-device-pixel-ratio fallback when resolution dppx is unsupported');
    assert.equal(first.listeners.get('change')?.length ?? 0, 1);

    win.devicePixelRatio = 1;
    first.matches = false;
    first.dispatchEvent({ type: 'change' });
    assert.deepEqual(events, [{ kind: 'dpr', scale: 1 }]);
    assert.equal(first.listeners.get('change')?.length ?? 0, 0, 'old fallback listener detached');
    const second = queries.get('(-webkit-device-pixel-ratio: 1)');
    assert.ok(second && (second.listeners.get('change')?.length ?? 0) === 1, 're-armed on new DPR');

    dispose();
    assert.equal(second.listeners.get('change')?.length ?? 0, 0, 'dispose detaches DPR fallback listener');
});

test('viewport detects live devicePixelRatio changes on resize, visualViewport, and visibility without duplicate churn', async () => {
    const { doc, win, body, visualViewport } = installDom({ width: 1100, height: 750 });
    win.devicePixelRatio = 1;
    const queries = new Map();
    Object.defineProperty(globalThis, 'matchMedia', {
        value: (query) => {
            const target = Object.assign(new FakeEventTarget(), {
                matches: query === `(resolution: ${win.devicePixelRatio}dppx)`,
            });
            queries.set(query, target);
            return target;
        },
        configurable: true,
    });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();
    events.length = 0;

    const q1 = queries.get('(resolution: 1dppx)');
    assert.equal(q1.listeners.get('change')?.length ?? 0, 1);

    // Browser zoom / CDP DPR override followed by window resize without matchMedia firing.
    win.devicePixelRatio = 2;
    q1.matches = false;
    win.dispatchEvent({ type: 'resize' });
    assert.equal(events.length, 2);
    assert.deepEqual(events[0], { kind: 'dpr', scale: 2 });
    assert.equal(events[1].kind, 'viewport');
    assert.equal(q1.listeners.get('change')?.length ?? 0, 0, 'old resolution query listener detached on resize re-arm');
    const q2 = queries.get('(resolution: 2dppx)');
    assert.equal(q2.listeners.get('change')?.length ?? 0, 1, 'resolution query re-armed on new DPR');

    // Repeated resize at unchanged DPR must not re-emit dpr.
    events.length = 0;
    win.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.map(e => e.kind), ['viewport']);

    // Spurious change event at unchanged DPR must not emit dpr, and must keep the listener armed.
    events.length = 0;
    q2.dispatchEvent({ type: 'change' });
    assert.deepEqual(events, []);
    const q2Rearmed = queries.get('(resolution: 2dppx)');
    assert.equal(q2Rearmed.listeners.get('change')?.length ?? 0, 1, 'one-shot listener re-armed after spurious change');

    // matchMedia firing first followed by visualViewport resize emits dpr only once.
    events.length = 0;
    win.devicePixelRatio = 1.5;
    q2Rearmed.matches = false;
    q2Rearmed.dispatchEvent({ type: 'change' });
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.equal(events.length, 2);
    assert.deepEqual(events[0], { kind: 'dpr', scale: 1.5 });
    assert.equal(events[1].kind, 'viewport');

    // visualViewport resize alone also catches DPR changes and re-arms.
    events.length = 0;
    win.devicePixelRatio = 1.25;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.equal(events.length, 2);
    assert.deepEqual(events[0], { kind: 'dpr', scale: 1.25 });
    assert.equal(events[1].kind, 'viewport');
    assert.equal(queries.get('(resolution: 1.25dppx)').listeners.get('change')?.length ?? 0, 1);

    // DPR changed while hidden emits when the document becomes visible again, not on hide.
    events.length = 0;
    doc.hidden = true;
    win.devicePixelRatio = 2.5;
    doc.dispatchEvent({ type: 'visibilitychange' });
    assert.deepEqual(events, [{ kind: 'visibility', visible: false, focused: true }]);
    events.length = 0;
    doc.hidden = false;
    doc.dispatchEvent({ type: 'visibilitychange' });
    assert.deepEqual(events, [
        { kind: 'dpr', scale: 2.5 },
        { kind: 'visibility', visible: true, focused: true },
    ]);

    const active = queries.get('(resolution: 2.5dppx)');
    dispose();
    assert.equal(active.listeners.get('change')?.length ?? 0, 0, 'dispose detaches active resolution listener');
    events.length = 0;
    win.devicePixelRatio = 3;
    win.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events, []);
});

test('viewport watches canvas device-pixel-content-box for fractional DPR changes and degrades when unsupported', async () => {
    const { doc, win, body } = installDom({ width: 800, height: 600 });
    win.devicePixelRatio = 1;
    const seen = [];
    class SpyResizeObserver {
        constructor(cb) {
            this.cb = cb;
            this.calls = [];
            this.disconnected = false;
            seen.push(this);
        }
        observe(target, options) { this.calls.push({ target, options }); }
        disconnect() { this.disconnected = true; }
        trigger() { if (!this.disconnected) this.cb([]); }
    }
    Object.defineProperty(globalThis, 'ResizeObserver', { value: SpyResizeObserver, configurable: true });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();
    events.length = 0;

    const dprObs = seen.find(o => o.calls.some(c => c.target === canvas && c.options?.box === 'device-pixel-content-box'));
    assert.ok(dprObs, 'canvas must be observed with device-pixel-content-box when supported');

    // No event when DPR is unchanged.
    dprObs.trigger();
    assert.deepEqual(events, []);

    // Fractional DPR update caught even without window resize or matchMedia change.
    win.devicePixelRatio = 1.250000023841858;
    dprObs.trigger();
    assert.deepEqual(events, [{ kind: 'dpr', scale: 1.250000023841858 }]);

    dispose();
    assert.equal(dprObs.disconnected, true, 'dispose disconnects canvas device-pixel-content-box observer');

    // Safari / older WebKit throws TypeError on box: 'device-pixel-content-box'.
    const fallbackSeen = [];
    class ThrowingDpcbObserver {
        constructor(cb) {
            this.cb = cb;
            this.disconnected = false;
            this.rejected = false;
            fallbackSeen.push(this);
        }
        observe(_target, options) {
            if (options?.box === 'device-pixel-content-box') {
                this.rejected = true;
                throw new TypeError('unsupported box');
            }
        }
        disconnect() { this.disconnected = true; }
    }
    Object.defineProperty(globalThis, 'ResizeObserver', { value: ThrowingDpcbObserver, configurable: true });
    win.devicePixelRatio = 1;
    const fallbackEvents = [];
    const disposeFallback = platform.viewport(canvas, msg => fallbackEvents.push(JSON.parse(msg)), false);
    await Promise.resolve();
    fallbackEvents.length = 0;

    const rejected = fallbackSeen.find(o => o.rejected);
    assert.ok(rejected && rejected.disconnected, 'rejected device-pixel-content-box observer is disconnected');
    win.devicePixelRatio = 2;
    win.dispatchEvent({ type: 'resize' });
    assert.deepEqual(fallbackEvents[0], { kind: 'dpr', scale: 2 });
    disposeFallback();
});

test('viewport normalizes invalid devicePixelRatio, catches pre-init DPR change, and stops after synchronous dispose', async () => {
    const { doc, win, body } = installDom({ width: 640, height: 480 });
    win.devicePixelRatio = 2;
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    let dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    // Change DPR before the deferred startup microtask runs.
    win.devicePixelRatio = 3;
    await Promise.resolve();
    assert.equal(events.length, 2);
    assert.equal(events[0].kind, 'init');
    assert.deepEqual(events[1], { kind: 'dpr', scale: 3 });

    // Non-positive / non-finite ratios normalize to 1 once without churning.
    events.length = 0;
    for (const bad of [0, Number.NaN, -2, Number.POSITIVE_INFINITY, undefined]) {
        win.devicePixelRatio = bad;
        win.dispatchEvent({ type: 'resize' });
    }
    assert.deepEqual(events.filter(e => e.kind === 'dpr'), [{ kind: 'dpr', scale: 1 }]);
    dispose();

    // Disposing inside the dpr callback during update suppresses the trailing viewport event.
    win.devicePixelRatio = 1;
    const syncEvents = [];
    dispose = platform.viewport(canvas, (msg) => {
        const parsed = JSON.parse(msg);
        syncEvents.push(parsed);
        if (parsed.kind === 'dpr') dispose();
    }, false);
    await Promise.resolve();
    syncEvents.length = 0;
    win.devicePixelRatio = 2;
    win.dispatchEvent({ type: 'resize' });
    assert.deepEqual(syncEvents, [{ kind: 'dpr', scale: 2 }]);
});

test('viewport startup microtask emits one combined init snapshot, respects dispose, and keeps live events separate', async () => {
    const { doc, win, body } = installDom({ width: 390, height: 844 });
    const queries = new Map();
    Object.defineProperty(globalThis, 'matchMedia', {
        value: (query) => {
            const target = Object.assign(new FakeEventTarget(), {
                matches: query === '(prefers-reduced-motion: reduce)'
                    || query === '(prefers-reduced-transparency: reduce)'
                    || query === '(hover: none)'
                    || query === '(pointer: coarse)'
                    || query === '(forced-colors: active)',
            });
            queries.set(query, target);
            return target;
        },
        configurable: true,
    });
    const palette = {
        Canvas: 'rgb(1, 2, 3)',
        CanvasText: 'rgb(4, 5, 6)',
        Highlight: 'rgb(7, 8, 9)',
        HighlightText: 'rgb(10, 11, 12)',
        GrayText: 'rgb(13, 14, 15)',
        ButtonFace: 'rgb(16, 17, 18)',
        ButtonText: 'rgb(19, 20, 21)',
        LinkText: 'rgb(22, 23, 24)',
    };
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: (el) => ({
            paddingTop: '12',
            paddingRight: '0',
            paddingBottom: '34',
            paddingLeft: '0',
            color: palette[el.style.color] ?? 'rgb(0, 0, 0)',
        }),
        configurable: true,
    });
    doc.hidden = true;
    doc.hasFocus = () => false;

    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    assert.equal(events.length, 0, 'startup snapshot must defer until the microtask');
    await Promise.resolve();

    assert.deepEqual(events, [{
        kind: 'init',
        h: 844,
        insets: [12, 0, 34, 0],
        visual: [0, 844, 844],
        reduced: true,
        reducedTransparency: true,
        hover: false,
        coarse: true,
        colors: [
            [1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12],
            [13, 14, 15], [16, 17, 18], [19, 20, 21], [22, 23, 24],
        ],
        increased: true,
        textScale: 1,
        focused: false,
        visible: false,
    }]);

    // Ongoing listener events continue to emit their individual kinds.
    events.length = 0;
    queries.get('(prefers-reduced-motion: reduce)').matches = false;
    queries.get('(prefers-reduced-motion: reduce)').dispatchEvent({ type: 'change' });
    queries.get('(prefers-reduced-transparency: reduce)').matches = false;
    queries.get('(prefers-reduced-transparency: reduce)').dispatchEvent({ type: 'change' });
    queries.get('(forced-colors: active)').matches = false;
    queries.get('(forced-colors: active)').dispatchEvent({ type: 'change' });
    doc.hidden = false;
    doc.hasFocus = () => true;
    win.dispatchEvent({ type: 'focus' });
    doc.dispatchEvent({ type: 'visibilitychange' });
    assert.deepEqual(events, [
        { kind: 'motion', reduced: false },
        { kind: 'transparency', reduced: false },
        { kind: 'contrast', colors: null, increased: false },
        { kind: 'focus', focused: true },
        { kind: 'visibility', visible: true, focused: true },
    ]);
    dispose();

    // Disposing before the startup microtask fires suppresses the init callback.
    const canceled = [];
    const disposeEarly = platform.viewport(canvas, msg => canceled.push(JSON.parse(msg)), false);
    disposeEarly();
    await Promise.resolve();
    assert.deepEqual(canceled, []);
});

test('viewport tracks prefers-contrast: more alongside forced-colors and cleans up on dispose', async () => {
    const { doc, body } = installDom({ width: 390, height: 844 });
    const queries = new Map();
    Object.defineProperty(globalThis, 'matchMedia', {
        value: (query) => {
            const target = Object.assign(new FakeEventTarget(), {
                matches: query === '(prefers-contrast: more)',
            });
            queries.set(query, target);
            return target;
        },
        configurable: true,
    });
    const palette = {
        Canvas: 'rgb(10, 10, 10)',
        CanvasText: 'rgb(250, 250, 250)',
        Highlight: 'rgb(0, 120, 215)',
        HighlightText: 'rgb(255, 255, 255)',
        GrayText: 'rgb(128, 128, 128)',
        ButtonFace: 'rgb(30, 30, 30)',
        ButtonText: 'rgb(255, 255, 255)',
        LinkText: 'rgb(80, 160, 255)',
    };
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: (el) => ({
            paddingTop: '0',
            paddingRight: '0',
            paddingBottom: '0',
            paddingLeft: '0',
            color: palette[el.style.color] ?? 'rgb(0, 0, 0)',
        }),
        configurable: true,
    });

    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();

    // Startup snapshot with prefers-contrast: more alone (macOS/iOS/Linux browsers).
    assert.equal(events.length, 1);
    assert.equal(events[0].kind, 'init');
    assert.equal(events[0].colors, null);
    assert.equal(events[0].increased, true);

    // Live toggle off -> on on prefers-contrast: more.
    events.length = 0;
    const more = queries.get('(prefers-contrast: more)');
    const forced = queries.get('(forced-colors: active)');
    more.matches = false;
    more.dispatchEvent({ type: 'change' });
    more.matches = true;
    more.dispatchEvent({ type: 'change' });

    // forced-colors: active alone still reports increased: true even when prefers-contrast: more is false.
    more.matches = false;
    forced.matches = true;
    forced.dispatchEvent({ type: 'change' });

    assert.deepEqual(events, [
        { kind: 'contrast', colors: null, increased: false },
        { kind: 'contrast', colors: null, increased: true },
        {
            kind: 'contrast',
            colors: [
                [10, 10, 10], [250, 250, 250], [0, 120, 215], [255, 255, 255],
                [128, 128, 128], [30, 30, 30], [255, 255, 255], [80, 160, 255],
            ],
            increased: true,
        },
    ]);

    // Dispose detaches both contrast media query listeners.
    dispose();
    events.length = 0;
    more.matches = true;
    more.dispatchEvent({ type: 'change' });
    forced.matches = false;
    forced.dispatchEvent({ type: 'change' });
    assert.deepEqual(events, []);
});

function makeInlineCanvas({
    parentWidth = 478,
    inlineStyles = {},
    attrs = {},
    stylesheetHeight = null,
    aspectRatio = null,
    flexHeight = null,
    minHeight = 0,
    maxHeight = Infinity,
    minHeightAutoMax = null,
    hidden = false,
    computedMap = null,
    computedStyle = null,
    parentElement = null,
    parentComputedStyle = null,
    parentRect = null,
    rootNode = undefined,
    ownerDocument = undefined,
    isConnected = undefined,
} = {}) {
    const state = { stylesheetHeight, aspectRatio, flexHeight, hidden, computedMap, minHeightAutoMax };
    const props = new Map(Object.entries(inlineStyles));
    const priorities = new Map();
    const attributes = new Map(Object.entries(attrs).map(([k, v]) => [k, String(v)]));
    const probes = [];
    const canvas = {
        style: {
            setProperty(name, value, priority = '') {
                props.set(name, String(value));
                if (priority) priorities.set(name, String(priority));
                else priorities.delete(name);
            },
            getPropertyValue(name) { return props.get(name) ?? ''; },
            getPropertyPriority(name) { return priorities.get(name) ?? ''; },
            removeProperty(name) { props.delete(name); priorities.delete(name); },
            get height() { return props.get('height') ?? ''; },
        },
        getAttribute(name) { return attributes.has(name) ? attributes.get(name) : null; },
        setAttribute(name, value) {
            attributes.set(name, String(value));
            if (name === 'width' || name === 'height') {
                probes.push({ op: 'set', name, value: String(value) });
            }
        },
        removeAttribute(name) {
            attributes.delete(name);
            if (name === 'width' || name === 'height') {
                probes.push({ op: 'remove', name });
            }
        },
        getBoundingClientRect() {
            if (state.hidden) return { width: 0, height: 0 };
            const px = v => {
                const s = String(v ?? '').trim().toLowerCase();
                if (!s.endsWith('px')) return 0;
                const n = Number.parseFloat(s);
                return Number.isFinite(n) && n > 0 ? n : 0;
            };
            const cs = inlineComputedStyles.get(canvas);
            const chromeX = cs ? px(cs.paddingLeft) + px(cs.paddingRight) + px(cs.borderLeftWidth) + px(cs.borderRightWidth) : 0;
            const chromeY = cs ? px(cs.paddingTop) + px(cs.paddingBottom) + px(cs.borderTopWidth) + px(cs.borderBottomWidth) : 0;
            const borderBox = String(cs?.boxSizing ?? '').trim().toLowerCase() === 'border-box';
            const contentW = Math.max(0, parentWidth - chromeX);
            const inlineH = props.get('height');
            const iw = Number(attributes.get('width') ?? 300);
            const ih = Number(attributes.get('height') ?? 150);
            const intrinsicContentH = contentW * (ih / iw);
            const intrinsicH = intrinsicContentH + chromeY;
            const clampBox = rawH => {
                if (borderBox) return Math.max(Math.min(rawH, maxHeight), minHeight, chromeY);
                const cH = Math.max(Math.min(rawH - chromeY, maxHeight), minHeight);
                return cH + chromeY;
            };
            let h;
            if (inlineH && inlineH !== 'auto') {
                h = parseFloat(inlineH);
                h = Math.max(Math.min(h, maxHeight), minHeight);
            } else if (state.stylesheetHeight !== null) {
                h = state.stylesheetHeight;
                if (state.minHeightAutoMax !== null && intrinsicH > h) {
                    h = Math.min(state.minHeightAutoMax, intrinsicH);
                }
                h = Math.max(Math.min(h, maxHeight), minHeight);
            } else if (state.flexHeight !== null) {
                h = state.flexHeight;
                if (state.minHeightAutoMax !== null && intrinsicH > h) {
                    h = Math.min(state.minHeightAutoMax, intrinsicH);
                }
                h = Math.max(Math.min(h, maxHeight), minHeight);
            } else if (props.get('aspect-ratio') && !props.get('aspect-ratio').toLowerCase().split(/\s+/).includes('auto')) {
                const parts = props.get('aspect-ratio').split('/').map(s => Number.parseFloat(s.trim()));
                const ratio = parts.length === 2 && parts[1] > 0 ? parts[0] / parts[1] : parts[0];
                h = Number.isFinite(ratio) && ratio > 0
                    ? clampBox(borderBox ? parentWidth / ratio : contentW / ratio + chromeY)
                    : clampBox(intrinsicH);
            } else if (state.aspectRatio !== null) {
                h = clampBox(borderBox ? parentWidth / state.aspectRatio : contentW / state.aspectRatio + chromeY);
            } else if (attributes.has('data-rune-fallback-height') && props.has('--rune-fallback-height')) {
                h = Math.max(Math.min(parseFloat(props.get('--rune-fallback-height')), maxHeight), minHeight);
            } else {
                h = clampBox(intrinsicH);
            }
            return { width: parentWidth, height: h };
        },
    };
    if (parentElement) canvas.parentElement = parentElement;
    else if (parentComputedStyle || parentRect) {
        const parent = {};
        if (parentRect) parent.getBoundingClientRect = () => parentRect;
        if (parentComputedStyle) inlineComputedStyles.set(parent, parentComputedStyle);
        canvas.parentElement = parent;
    }
    if (parentElement && parentComputedStyle) inlineComputedStyles.set(parentElement, parentComputedStyle);
    if (rootNode !== undefined) canvas.getRootNode = () => rootNode;
    if (ownerDocument !== undefined) canvas.ownerDocument = ownerDocument;
    if (isConnected !== undefined) canvas.isConnected = isConnected;
    if (computedMap !== null) {
        canvas.computedStyleMap = () => ({ get: name => state.computedMap?.[name] });
    }
    if (computedStyle || minHeight > 0 || Number.isFinite(maxHeight)) {
        inlineComputedStyles.set(canvas, {
            paddingTop: '0', paddingRight: '0', paddingBottom: '0', paddingLeft: '0',
            ...(minHeight > 0 ? { minHeight: `${minHeight}px` } : {}),
            ...(Number.isFinite(maxHeight) ? { maxHeight: `${maxHeight}px` } : {}),
            ...(computedStyle ?? {}),
        });
    }
    return { canvas, props, attributes, probes, state };
}

test('styleInlineCanvas sets AppSpec height when page gave none and preserves page-owned styles and heights', () => {
    installDom();

    // 1. Exact issue repro: 478 px parent, inline width only -> browser defaults to 2:1 (239 px).
    // Must set height to AppSpec::size.1 (560px) and leave width/height HTML attributes absent.
    {
        const { canvas, props, attributes } = makeInlineCanvas({
            parentWidth: 478,
            inlineStyles: { display: 'block', width: '100%' },
        });
        assert.equal(canvas.getBoundingClientRect().height, 239);
        platform.styleInlineCanvas(canvas, 560, false);
        assert.equal(props.get('display'), 'block');
        assert.equal(props.get('width'), '100%');
        assert.equal(props.get('height'), '560px');
        assert.equal(props.get('touch-action'), 'none');
        assert.equal(props.get('outline'), 'none');
        assert.equal(props.get('user-select'), 'none');
        assert.equal(props.get('-webkit-user-select'), 'none');
        assert.equal(props.get('-webkit-touch-callout'), 'none');
        assert.equal(props.get('-webkit-tap-highlight-color'), 'transparent');
        assert.equal(canvas.getBoundingClientRect().height, 560);
        assert.equal(attributes.has('width'), false, 'probe must not leave width attribute behind');
        assert.equal(attributes.has('height'), false, 'probe must not leave height attribute behind');
    }

    // 2. Existing inline style height and unrelated properties are preserved (not clobbered).
    {
        const { canvas, props } = makeInlineCanvas({
            parentWidth: 478,
            inlineStyles: { height: '400px', 'border-radius': '12px' },
        });
        platform.styleInlineCanvas(canvas, 560, false);
        assert.equal(props.get('height'), '400px');
        assert.equal(props.get('border-radius'), '12px');
        assert.equal(props.get('width'), '100%');
    }

    // 3. Stylesheet height (even when it happens to equal width / 2 = 239 px) is respected,
    // and existing HTML width/height attributes are restored verbatim.
    {
        const { canvas, props, attributes } = makeInlineCanvas({
            parentWidth: 478,
            stylesheetHeight: 239,
            attrs: { width: '480', height: '320' },
        });
        platform.styleInlineCanvas(canvas, 560, false);
        assert.equal(props.has('height'), false, 'must not override stylesheet height with inline style');
        assert.equal(attributes.get('width'), '480');
        assert.equal(attributes.get('height'), '320');
    }

    // 4. CSS aspect-ratio and flex/grid stretched height are respected.
    {
        const aspect = makeInlineCanvas({ parentWidth: 478, aspectRatio: 16 / 9 });
        platform.styleInlineCanvas(aspect.canvas, 560, false);
        assert.equal(aspect.props.has('height'), false);

        const flex = makeInlineCanvas({ parentWidth: 478, flexHeight: 360 });
        platform.styleInlineCanvas(flex.canvas, 560, false);
        assert.equal(flex.props.has('height'), false);
    }

    // 5. min-height or max-height alone still falls back to AppSpec::size.1 so CSS bounds apply to it.
    {
        const maxOnly = makeInlineCanvas({ parentWidth: 478, maxHeight: 200 });
        platform.styleInlineCanvas(maxOnly.canvas, 560, false);
        assert.equal(maxOnly.props.get('height'), '560px');

        const minOnly = makeInlineCanvas({ parentWidth: 478, minHeight: 300 });
        platform.styleInlineCanvas(minOnly.canvas, 560, false);
        assert.equal(minOnly.props.get('height'), '560px');
    }

    // 6. Hidden (display:none) canvas falls back via computedStyleMap / getComputedStyle.
    {
        const hiddenAuto = makeInlineCanvas({
            hidden: true,
            computedMap: { height: 'auto', 'aspect-ratio': 'auto' },
        });
        platform.styleInlineCanvas(hiddenAuto.canvas, 560, false);
        assert.equal(hiddenAuto.props.get('height'), '560px');

        const hiddenStyled = makeInlineCanvas({
            hidden: true,
            computedMap: { height: '400px', 'aspect-ratio': 'auto' },
        });
        platform.styleInlineCanvas(hiddenStyled.canvas, 560, false);
        assert.equal(hiddenStyled.props.has('height'), false);

        Object.defineProperty(globalThis, 'getComputedStyle', {
            value: () => ({ height: 'auto', aspectRatio: 'auto' }),
            configurable: true,
        });
        const hiddenFallbackAuto = makeInlineCanvas({ hidden: true });
        platform.styleInlineCanvas(hiddenFallbackAuto.canvas, 560, false);
        assert.equal(hiddenFallbackAuto.props.get('height'), '560px');

        Object.defineProperty(globalThis, 'getComputedStyle', {
            value: () => ({ height: '420px', aspectRatio: 'auto' }),
            configurable: true,
        });
        const hiddenFallbackCss = makeInlineCanvas({ hidden: true });
        platform.styleInlineCanvas(hiddenFallbackCss.canvas, 560, false);
        assert.equal(hiddenFallbackCss.props.has('height'), false);
    }

    // 7. fit_content_height sets pan-y and leaves height unset for start_app's content measurement;
    // non-positive or non-finite specHeight leaves height unset.
    {
        const fit = makeInlineCanvas({ parentWidth: 478 });
        platform.styleInlineCanvas(fit.canvas, 560, true);
        assert.equal(fit.props.get('touch-action'), 'pan-y pinch-zoom');
        assert.equal(fit.props.has('height'), false);

        for (const bad of [0, -10, Number.NaN]) {
            const c = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(c.canvas, bad, false);
            assert.equal(c.props.has('height'), false);
        }
    }
});

test('styleInlineCanvas avoids min-height: auto blowout, preserves stylesheet/flex/grid sizing, and supports recovery', () => {
    const origSheet = globalThis.CSSStyleSheet;
    const origShadow = globalThis.ShadowRoot;
    class FakeCSSStyleSheet {
        constructor() { this.cssText = ''; }
        replaceSync(text) { this.cssText = text; }
    }
    class FakeShadowRoot extends FakeElement {
        constructor(ownerDocument, host) {
            super('shadow-root');
            this.nodeType = 11;
            this.ownerDocument = ownerDocument;
            this.host = host;
            this.adoptedStyleSheets = [];
        }
    }
    try {
        // 1. min-height: auto grid/flex ancestor where 1x100 would inflate 984 -> 1036:
        //    with computedStyleMap (stylesheet height: 100%), skips probing altogether.
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const { canvas, props, attributes, probes } = makeInlineCanvas({
                parentWidth: 1000,
                stylesheetHeight: 984,
                minHeightAutoMax: 1036,
                computedMap: { height: '100%', 'aspect-ratio': 'auto' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(canvas, 480, false);
            assert.equal(props.has('height'), false);
            assert.equal(attributes.has('data-rune-fallback-height'), false);
            assert.equal(probes.length, 0, 'computedStyleMap height: 100% must skip attribute probing');
        }

        // 2. Same min-height: auto ancestor WITHOUT computedStyleMap (e.g. Firefox):
        //    shrink probe keeps 984, own min-height is auto (not clamping), so no expanding probe runs.
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const { canvas, props, attributes, probes } = makeInlineCanvas({
                parentWidth: 1000,
                stylesheetHeight: 984,
                minHeightAutoMax: 1036,
                computedStyle: { minHeight: 'auto', height: '984px', aspectRatio: 'auto' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(canvas, 480, false);
            assert.equal(props.has('height'), false);
            assert.equal(attributes.has('data-rune-fallback-height'), false);
            assert.equal(
                probes.some(p => p.name === 'width' && p.value === '1'),
                false,
                'must never run a 1x100 blowout probe',
            );
            assert.equal(attributes.has('width'), false);
            assert.equal(attributes.has('height'), false);
        }

        // 3. Flex/grid-stretched canvas with height: auto inside min-height: auto ancestor is not pinned.
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const { canvas, props, attributes } = makeInlineCanvas({
                parentWidth: 800,
                flexHeight: 620,
                minHeightAutoMax: 700,
                computedMap: { height: 'auto', 'aspect-ratio': 'auto' },
                computedStyle: { minHeight: 'auto', alignSelf: 'auto' },
                parentComputedStyle: { display: 'grid', alignItems: 'stretch' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(canvas, 480, false);
            assert.equal(props.has('height'), false);
            assert.equal(attributes.has('data-rune-fallback-height'), false);
        }

        // 4. Stylesheet height: 100% against an initially indefinite parent is not pinned when
        //    computedStyleMap reports 100%, and inline aspect-ratio is also respected up front.
        {
            installDom();
            const indefinite = makeInlineCanvas({
                parentWidth: 478,
                computedMap: { height: '100%', 'aspect-ratio': 'auto' },
            });
            platform.styleInlineCanvas(indefinite.canvas, 480, false);
            assert.equal(indefinite.props.has('height'), false);
            assert.equal(indefinite.probes.length, 0);

            const inlineAr = makeInlineCanvas({
                parentWidth: 478,
                inlineStyles: { 'aspect-ratio': '16 / 9' },
            });
            platform.styleInlineCanvas(inlineAr.canvas, 480, false);
            assert.equal(inlineAr.props.has('height'), false);
            assert.equal(inlineAr.probes.length, 0);

            const cssAr = makeInlineCanvas({
                parentWidth: 478,
                computedStyle: { aspectRatio: '16 / 9' },
            });
            platform.styleInlineCanvas(cssAr.canvas, 480, false);
            assert.equal(cssAr.props.has('height'), false);
            assert.equal(cssAr.probes.length, 0);
        }

        // 5. Initially-hidden (display: none, before === 0) canvas inside stretching flex or grid parent.
        {
            installDom();
            const hiddenRowFlex = makeInlineCanvas({
                hidden: true,
                computedMap: { height: 'auto', 'aspect-ratio': 'auto' },
                computedStyle: { alignSelf: 'auto', position: 'static' },
                parentComputedStyle: { display: 'flex', flexDirection: 'row', alignItems: 'normal' },
            });
            platform.styleInlineCanvas(hiddenRowFlex.canvas, 480, false);
            assert.equal(hiddenRowFlex.props.has('height'), false);

            const hiddenColFlexGrow = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', flexGrow: '1', flexBasis: '0%' },
                parentComputedStyle: { display: 'flex', flexDirection: 'column' },
            });
            platform.styleInlineCanvas(hiddenColFlexGrow.canvas, 480, false);
            assert.equal(hiddenColFlexGrow.props.has('height'), false);

            const hiddenColFlexAuto = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', flexGrow: '0', flexBasis: 'auto' },
                parentComputedStyle: { display: 'flex', flexDirection: 'column' },
            });
            platform.styleInlineCanvas(hiddenColFlexAuto.canvas, 480, false);
            assert.equal(hiddenColFlexAuto.props.get('height'), '480px');

            const hiddenGrid = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', alignSelf: 'stretch' },
                parentComputedStyle: { display: 'grid', alignItems: 'start' },
            });
            platform.styleInlineCanvas(hiddenGrid.canvas, 480, false);
            assert.equal(hiddenGrid.props.has('height'), false);

            const hiddenCentered = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', alignSelf: 'center' },
                parentComputedStyle: { display: 'flex', flexDirection: 'row', alignItems: 'stretch' },
            });
            platform.styleInlineCanvas(hiddenCentered.canvas, 480, false);
            assert.equal(hiddenCentered.props.get('height'), '480px');
        }

        // 6. Bare unstyled canvas adopts a single zero-specificity :where() rule per document and
        //    shares it with ShadowRoot (never pinning inline height when stylesheets work).
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            Object.defineProperty(globalThis, 'ShadowRoot', { value: FakeShadowRoot, configurable: true });

            const first = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            const second = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            platform.styleInlineCanvas(first.canvas, 480, false);
            platform.styleInlineCanvas(second.canvas, 320, false);

            assert.equal(first.props.has('height'), false);
            assert.equal(first.props.get('--rune-fallback-height'), '480px');
            assert.equal(first.attributes.get('data-rune-fallback-height'), '');
            assert.equal(second.props.get('--rune-fallback-height'), '320px');
            assert.equal(doc.adoptedStyleSheets.length, 1);
            assert.equal(
                doc.adoptedStyleSheets[0].cssText,
                '@layer rune-fallback{:where([data-rune-fallback-height]){height:var(--rune-fallback-height)}}',
            );

            const host = new FakeElement('div');
            const shadow = new FakeShadowRoot(doc, host);
            const inShadow = makeInlineCanvas({ parentWidth: 478, rootNode: shadow, ownerDocument: doc });
            platform.styleInlineCanvas(inShadow.canvas, 512, false);
            assert.equal(shadow.adoptedStyleSheets.length, 1);
            assert.equal(shadow.adoptedStyleSheets[0], doc.adoptedStyleSheets[0]);
            assert.equal(inShadow.props.get('--rune-fallback-height'), '512px');
            assert.equal(inShadow.attributes.get('data-rune-fallback-height'), '');
        }

        // 7. Strict CSP / missing CSSStyleSheet: falls back to <style> only when `.sheet` is active,
        //    otherwise removes the blocked <style> and falls back to inline `height`.
        {
            const { doc } = installDom();
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: undefined, configurable: true });
            const head = new FakeElement('head');
            head.querySelector = () => head.children.find(c => c.hasAttribute('data-rune-fallback-sheet')) ?? null;
            doc.head = head;
            let allowStyleSheet = false;
            doc.createElement = tag => {
                const el = new FakeElement(tag);
                if (tag === 'style') el.sheet = allowStyleSheet ? {} : null;
                return el;
            };

            const blocked = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            platform.styleInlineCanvas(blocked.canvas, 480, false);
            assert.equal(head.children.length, 0, 'blocked <style> element must be removed');
            assert.equal(blocked.props.get('height'), '480px');
            assert.equal(blocked.attributes.has('data-rune-fallback-height'), false);

            allowStyleSheet = true;
            const allowed1 = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            const allowed2 = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            platform.styleInlineCanvas(allowed1.canvas, 480, false);
            platform.styleInlineCanvas(allowed2.canvas, 360, false);
            assert.equal(head.children.length, 1, '<style> fallback must be shared per root');
            assert.equal(allowed1.props.has('height'), false);
            assert.equal(allowed1.props.get('--rune-fallback-height'), '480px');
            assert.equal(allowed2.props.get('--rune-fallback-height'), '360px');

            // Detached canvas (getRootNode() === canvas) uses inline fallback.
            const detached = makeInlineCanvas({ parentWidth: 478 });
            detached.canvas.getRootNode = () => detached.canvas;
            platform.styleInlineCanvas(detached.canvas, 480, false);
            assert.equal(detached.props.get('height'), '480px');
        }

        // 8. Canvas clamped by its own min-height uses a modest proportional bump, never 1x100.
        {
            installDom();
            const minClamped = makeInlineCanvas({
                parentWidth: 478,
                minHeight: 300,
                computedStyle: { minHeight: '300px', paddingLeft: '10px', paddingRight: '10px' },
            });
            platform.styleInlineCanvas(minClamped.canvas, 560, false);
            assert.equal(minClamped.props.get('height'), '560px');
            assert.equal(minClamped.probes.some(p => p.name === 'width' && p.value === '1'), false);
            assert.equal(minClamped.probes.some(p => p.name === 'height' && p.value === '316'), true);
            assert.equal(minClamped.attributes.has('width'), false);
            assert.equal(minClamped.attributes.has('height'), false);

            // min-height smaller than before (e.g. 100px while a 1fr track holds 984px) does not expand.
            const minNotClamping = makeInlineCanvas({
                parentWidth: 1000,
                stylesheetHeight: 984,
                minHeight: 100,
                minHeightAutoMax: 1036,
                computedStyle: { minHeight: '100px' },
            });
            platform.styleInlineCanvas(minNotClamping.canvas, 480, false);
            assert.equal(minNotClamping.props.has('height'), false);
            assert.equal(minNotClamping.probes.some(p => p.name === 'height' && Number(p.value) > 1), false);
        }

        // 9. Pending stylesheet load clears the fallback (both :where and inline modes) once CSS sizes
        //    the canvas, and preserves any page-assigned inline height.
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const link = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = sel => (sel === 'link[rel~="stylesheet"]' ? [link] : []);

            const lateSheet = makeInlineCanvas({
                parentWidth: 478,
                computedMap: { height: 'auto', 'aspect-ratio': 'auto' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(lateSheet.canvas, 480, false);
            assert.equal(lateSheet.attributes.has('data-rune-fallback-height'), true);

            lateSheet.probes.length = 0;
            lateSheet.state.stylesheetHeight = 600;
            lateSheet.state.computedMap = { height: '600px', 'aspect-ratio': 'auto' };
            link.sheet = {};
            link.dispatchEvent({ type: 'load' });
            assert.equal(lateSheet.attributes.has('data-rune-fallback-height'), false);
            assert.equal(lateSheet.props.has('--rune-fallback-height'), false);
            assert.equal(lateSheet.probes.length, 0, 'recovery must not mutate width/height attributes');
            assert.equal(link.listeners.get('load')?.length ?? 0, 0);

            // Inline fallback mode WITHOUT computedStyleMap (e.g. Firefox + strict CSP): clears
            // when a late stylesheet resolves height to 600px (vs 239px intrinsic), and keeps the
            // 480px fallback when the loaded stylesheet leaves height unset — zero attr writes.
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: undefined, configurable: true });
            const link2 = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link2];
            const lateInline = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(lateInline.canvas, 480, false);
            assert.equal(lateInline.props.get('height'), '480px');
            lateInline.probes.length = 0;
            lateInline.state.stylesheetHeight = 600;
            link2.dispatchEvent({ type: 'load' });
            assert.equal(lateInline.props.has('height'), false);
            assert.equal(lateInline.probes.length, 0);

            const link2b = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link2b];
            const lateInlineUnstyled = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(lateInlineUnstyled.canvas, 480, false);
            assert.equal(lateInlineUnstyled.props.get('height'), '480px');
            lateInlineUnstyled.probes.length = 0;
            link2b.dispatchEvent({ type: 'load' });
            assert.equal(lateInlineUnstyled.props.get('height'), '480px');
            assert.equal(lateInlineUnstyled.probes.length, 0);

            // Inline fallback mode WITH computedStyleMap also clears on late stylesheet load.
            const link2c = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link2c];
            const lateInlineTyped = makeInlineCanvas({
                parentWidth: 478,
                computedMap: { height: 'auto', 'aspect-ratio': 'auto' },
            });
            platform.styleInlineCanvas(lateInlineTyped.canvas, 480, false);
            lateInlineTyped.probes.length = 0;
            lateInlineTyped.state.stylesheetHeight = 500;
            lateInlineTyped.state.computedMap = { height: '500px', 'aspect-ratio': 'auto' };
            link2c.dispatchEvent({ type: 'load' });
            assert.equal(lateInlineTyped.props.has('height'), false);
            assert.equal(lateInlineTyped.probes.length, 0);

            // Coincident-height case without computedStyleMap (400x200 intrinsic AND stylesheet
            // height: 200px): CSS `aspect-ratio` probe clears fallback without touching attrs,
            // while a bare 400x200 canvas keeps fallback and restores prior inline `aspect-ratio`.
            const origCss = globalThis.CSS;
            Object.defineProperty(globalThis, 'CSS', {
                value: { supports: (prop) => prop === 'aspect-ratio' },
                configurable: true,
            });
            try {
                const linkCoinc = Object.assign(new FakeEventTarget(), { sheet: null });
                doc.querySelectorAll = () => [linkCoinc];
                const coincStyled = makeInlineCanvas({
                    parentWidth: 400,
                    attrs: { width: '400', height: '200' },
                });
                platform.styleInlineCanvas(coincStyled.canvas, 480, false);
                assert.equal(coincStyled.props.get('height'), '480px');
                coincStyled.probes.length = 0;
                coincStyled.state.stylesheetHeight = 200;
                linkCoinc.dispatchEvent({ type: 'load' });
                assert.equal(coincStyled.props.has('height'), false);
                assert.equal(coincStyled.props.has('aspect-ratio'), false);
                assert.equal(coincStyled.probes.length, 0);

                const linkCoincBare = Object.assign(new FakeEventTarget(), { sheet: null });
                doc.querySelectorAll = () => [linkCoincBare];
                const coincBare = makeInlineCanvas({
                    parentWidth: 400,
                    attrs: { width: '400', height: '200' },
                });
                coincBare.canvas.style.setProperty('aspect-ratio', 'auto 2 / 1', 'important');
                platform.styleInlineCanvas(coincBare.canvas, 480, false);
                coincBare.probes.length = 0;
                linkCoincBare.dispatchEvent({ type: 'load' });
                assert.equal(coincBare.props.get('height'), '480px');
                assert.equal(coincBare.canvas.style.getPropertyValue('aspect-ratio'), 'auto 2 / 1');
                assert.equal(coincBare.canvas.style.getPropertyPriority('aspect-ratio'), 'important');
                assert.equal(coincBare.probes.length, 0);

                // CSS Sizing 4 §5.1: explicit CSS `aspect-ratio` respects `box-sizing: border-box`
                // (400 / 316 -> 316 px border box, NOT 336 px), while `content-box` adds padding.
                const linkBorderBox = Object.assign(new FakeEventTarget(), { sheet: null });
                doc.querySelectorAll = () => [linkBorderBox];
                const borderBoxBare = makeInlineCanvas({
                    parentWidth: 400,
                    attrs: { width: '400', height: '280' },
                    minHeight: 300,
                    computedStyle: { boxSizing: 'border-box', paddingTop: '10px', paddingBottom: '10px', minHeight: '300px' },
                });
                platform.styleInlineCanvas(borderBoxBare.canvas, 480, false);
                assert.equal(borderBoxBare.props.get('height'), '480px');
                borderBoxBare.probes.length = 0;
                linkBorderBox.dispatchEvent({ type: 'load' });
                assert.equal(borderBoxBare.props.get('height'), '480px');
                assert.equal(borderBoxBare.props.has('aspect-ratio'), false);
                assert.equal(borderBoxBare.probes.length, 0);

                const linkContentBox = Object.assign(new FakeEventTarget(), { sheet: null });
                doc.querySelectorAll = () => [linkContentBox];
                const contentBoxBare = makeInlineCanvas({
                    parentWidth: 400,
                    attrs: { width: '400', height: '280' },
                    minHeight: 280,
                    computedStyle: { boxSizing: 'content-box', paddingTop: '10px', paddingBottom: '10px', minHeight: '280px' },
                });
                platform.styleInlineCanvas(contentBoxBare.canvas, 480, false);
                assert.equal(contentBoxBare.props.get('height'), '480px');
                contentBoxBare.probes.length = 0;
                linkContentBox.dispatchEvent({ type: 'load' });
                assert.equal(contentBoxBare.props.get('height'), '480px');
                assert.equal(contentBoxBare.props.has('aspect-ratio'), false);
                assert.equal(contentBoxBare.probes.length, 0);
            } finally {
                if (origCss === undefined) delete globalThis.CSS;
                else Object.defineProperty(globalThis, 'CSS', { value: origCss, configurable: true });
            }

            // Author-overwritten inline height is never cleared when the stylesheet finishes.
            const link3 = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link3];
            const authorSet = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(authorSet.canvas, 480, false);
            authorSet.canvas.style.setProperty('height', '250px');
            link3.dispatchEvent({ type: 'load' });
            assert.equal(authorSet.props.get('height'), '250px');
        }

        // 10. Initially-hidden canvas whose parent itself is display:none re-checks once on reveal
        //     and drops the fallback when revealed inside a stretching flex container; viewport
        //     dispose cleans up the observer if unmounted while still hidden.
        {
            const { observers } = installDom();
            const revealed = makeInlineCanvas({
                parentWidth: 600,
                hidden: true,
                computedStyle: { height: 'auto' },
                parentComputedStyle: { display: 'none' },
            });
            platform.styleInlineCanvas(revealed.canvas, 480, false);
            assert.equal(revealed.props.get('height'), '480px');
            assert.equal(observers.length, 1);
            const revealObs = observers[0];

            // Still hidden -> stays armed and keeps fallback.
            revealObs.trigger();
            assert.equal(revealObs.disconnected, false);
            assert.equal(revealed.props.get('height'), '480px');

            // Revealed inside a 520px flex row -> drops fallback and disconnects observer (no attr probe).
            revealed.probes.length = 0;
            revealed.state.hidden = false;
            revealed.state.flexHeight = 520;
            inlineComputedStyles.set(revealed.canvas.parentElement, { display: 'flex', flexDirection: 'row', alignItems: 'stretch' });
            revealObs.trigger();
            assert.equal(revealObs.disconnected, true);
            assert.equal(revealed.props.has('height'), false);
            assert.equal(revealed.probes.length, 0);

            // fitHeight = true skips fallback even when CSSStyleSheet is available.
            const { doc: fitDoc, observers: fitObs } = installDom();
            fitDoc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const fit = makeInlineCanvas({ parentWidth: 478, rootNode: fitDoc, ownerDocument: fitDoc });
            platform.styleInlineCanvas(fit.canvas, 480, true);
            assert.equal(fit.props.get('touch-action'), 'pan-y pinch-zoom');
            assert.equal(fit.props.has('height'), false);
            assert.equal(fit.attributes.has('data-rune-fallback-height'), false);
            assert.equal(fitObs.length, 0);

            // viewport() dispose cleans up a pending hidden reveal observer on unmount.
            const { observers: unmountObs } = installDom();
            const unmounted = makeInlineCanvas({
                parentWidth: 478,
                hidden: true,
                computedStyle: { height: 'auto' },
                parentComputedStyle: { display: 'none' },
            });
            platform.styleInlineCanvas(unmounted.canvas, 480, false);
            const hiddenObs = unmountObs[0];
            assert.equal(hiddenObs.disconnected, false);
            const dispose = platform.viewport(unmounted.canvas, () => {}, true);
            dispose();
            assert.equal(hiddenObs.disconnected, true);
        }
    } finally {
        if (origSheet === undefined) delete globalThis.CSSStyleSheet;
        else Object.defineProperty(globalThis, 'CSSStyleSheet', { value: origSheet, configurable: true });
        if (origShadow === undefined) delete globalThis.ShadowRoot;
        else Object.defineProperty(globalThis, 'ShadowRoot', { value: origShadow, configurable: true });
    }
});

test('styleInlineCanvas handles auto aspect-ratio tokens, expected intrinsic probe bounds, cleanup, layered recovery, and hidden grid/0px cases', () => {
    const origSheet = globalThis.CSSStyleSheet;
    const origShadow = globalThis.ShadowRoot;
    const origMutation = globalThis.MutationObserver;
    const origWeakRef = globalThis.WeakRef;
    class FakeCSSStyleSheet {
        constructor({ rejectLayer = false } = {}) {
            this.cssText = '';
            this.rejectLayer = rejectLayer;
            this.cssRules = [];
        }
        replaceSync(text) {
            this.cssText = text;
            this.cssRules = this.rejectLayer && text.startsWith('@layer') ? [] : [{ cssText: text }];
        }
    }
    const mutationObservers = [];
    class FakeMutationObserver {
        constructor(cb) {
            this.cb = cb;
            this.observed = [];
            this.disconnected = false;
            mutationObservers.push(this);
        }
        observe(target, options) { this.observed.push({ target, options }); }
        disconnect() { this.disconnected = true; }
        trigger(records) { if (!this.disconnected) this.cb(records); }
    }
    try {
        // 1. HTML-derived `auto 300 / 150` (and `auto 16 / 9`) aspect-ratio does NOT skip fallback,
        //    and later recovery (e.g. after Rune writes backing width/height) does NOT discard it.
        {
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            const link = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link];

            const htmlRatio = makeInlineCanvas({
                parentWidth: 478,
                attrs: { width: '300', height: '150' },
                computedMap: { height: 'auto', 'aspect-ratio': 'auto 300 / 150' },
                computedStyle: { aspectRatio: 'auto 300 / 150' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(htmlRatio.canvas, 480, false);
            assert.equal(htmlRatio.attributes.get('data-rune-fallback-height'), '');
            assert.equal(htmlRatio.props.get('--rune-fallback-height'), '480px');

            // Simulate Rune writing new backing attributes before a stylesheet finishes loading.
            htmlRatio.state.computedMap = { height: 'auto', 'aspect-ratio': 'auto 956 / 960' };
            inlineComputedStyles.set(htmlRatio.canvas, { aspectRatio: 'auto 956 / 960' });
            link.sheet = {};
            link.dispatchEvent({ type: 'load' });
            assert.equal(htmlRatio.attributes.get('data-rune-fallback-height'), '');
            assert.equal(htmlRatio.props.get('--rune-fallback-height'), '480px');

            // Without computedStyleMap, `auto 300 / 150` in getComputedStyle also gets fallback.
            const htmlRatioNoOm = makeInlineCanvas({
                parentWidth: 478,
                computedStyle: { aspectRatio: 'auto 300 / 150' },
            });
            platform.styleInlineCanvas(htmlRatioNoOm.canvas, 480, false);
            assert.equal(htmlRatioNoOm.props.get('height'), '480px');

            // Inline `aspect-ratio: auto 16 / 9` also uses intrinsic ratio on replaced `<canvas>`.
            const inlineAutoRatio = makeInlineCanvas({
                parentWidth: 478,
                inlineStyles: { 'aspect-ratio': 'auto 16 / 9' },
            });
            platform.styleInlineCanvas(inlineAutoRatio.canvas, 480, false);
            assert.equal(inlineAutoRatio.props.get('height'), '480px');
        }

        // 2. Explicit authored `aspect-ratio: 16 / 9` (no `auto` token) skips probing and fallback.
        {
            installDom();
            const explicit = makeInlineCanvas({
                parentWidth: 478,
                computedMap: { height: 'auto', 'aspect-ratio': '16 / 9' },
            });
            platform.styleInlineCanvas(explicit.canvas, 480, false);
            assert.equal(explicit.props.has('height'), false);
            assert.equal(explicit.probes.length, 0);
        }

        // 3. Wide short grid (1200 px wide) recovering 400 -> 348 px during shrink probe does NOT
        //    falsely trigger fallback (expected intrinsic shrink height is ~1 px, not 348 px).
        {
            installDom();
            const props = new Map();
            const attrs = new Map();
            const wideShort = {
                style: {
                    setProperty(n, v) { props.set(n, String(v)); },
                    getPropertyValue(n) { return props.get(n) ?? ''; },
                    removeProperty(n) { props.delete(n); },
                    get height() { return props.get('height') ?? ''; },
                },
                getAttribute: n => (attrs.has(n) ? attrs.get(n) : null),
                setAttribute: (n, v) => attrs.set(n, String(v)),
                removeAttribute: n => attrs.delete(n),
                getBoundingClientRect() {
                    const iw = Number(attrs.get('width') ?? 300);
                    const ih = Number(attrs.get('height') ?? 150);
                    return { width: 1200, height: ih / iw <= 0.02 ? 348 : 400 };
                },
            };
            inlineComputedStyles.set(wideShort, { minHeight: 'auto', maxHeight: 'none', aspectRatio: 'auto' });
            platform.styleInlineCanvas(wideShort, 480, false);
            assert.equal(props.has('height'), false);
            assert.equal(attrs.has('width'), false);
            assert.equal(attrs.has('height'), false);

            // Clamped grow probe that only nudges 984 -> 990 (not expected ~1000) is also rejected.
            const growProps = new Map();
            const growAttrs = new Map();
            const partialGrow = {
                style: {
                    setProperty(n, v) { growProps.set(n, String(v)); },
                    getPropertyValue(n) { return growProps.get(n) ?? ''; },
                    removeProperty(n) { growProps.delete(n); },
                    get height() { return growProps.get('height') ?? ''; },
                },
                getAttribute: n => (growAttrs.has(n) ? growAttrs.get(n) : null),
                setAttribute: (n, v) => growAttrs.set(n, String(v)),
                removeAttribute: n => growAttrs.delete(n),
                getBoundingClientRect() {
                    const iw = Number(growAttrs.get('width') ?? 300);
                    const ih = Number(growAttrs.get('height') ?? 150);
                    return { width: 1200, height: 1200 * (ih / iw) > 984 ? 990 : 984 };
                },
            };
            inlineComputedStyles.set(partialGrow, { minHeight: '984px', maxHeight: 'none', aspectRatio: 'auto' });
            platform.styleInlineCanvas(partialGrow, 480, false);
            assert.equal(growProps.has('height'), false);

            // Border-box padding/border matches expected intrinsic height accurately.
            const padded = makeInlineCanvas({
                parentWidth: 500,
                computedStyle: {
                    boxSizing: 'border-box',
                    minHeight: '0px',
                    paddingTop: '10px',
                    paddingRight: '10px',
                    paddingBottom: '10px',
                    paddingLeft: '10px',
                    borderTopWidth: '2px',
                    borderRightWidth: '2px',
                    borderBottomWidth: '2px',
                    borderLeftWidth: '2px',
                },
            });
            platform.styleInlineCanvas(padded.canvas, 560, false);
            assert.equal(padded.props.get('height'), '560px');

            // Pre-existing 478x1 tiny canvas already at shrink floor gets modest upward probe.
            const tiny = makeInlineCanvas({
                parentWidth: 478,
                attrs: { width: '478', height: '1' },
                computedStyle: { minHeight: '0px' },
            });
            platform.styleInlineCanvas(tiny.canvas, 560, false);
            assert.equal(tiny.props.get('height'), '560px');
            assert.equal(tiny.attributes.get('width'), '478');
            assert.equal(tiny.attributes.get('height'), '1');

            // min-height clamped with max-height ceiling above it (300 -> 305 <= 316) still tracks intrinsic.
            const bounded = makeInlineCanvas({
                parentWidth: 478,
                minHeight: 300,
                maxHeight: 305,
                computedStyle: { minHeight: '300px', maxHeight: '305px' },
            });
            platform.styleInlineCanvas(bounded.canvas, 560, false);
            assert.equal(bounded.props.get('height'), '560px');
        }

        // 4. Early unmount via clearInlineCanvasStyle (before viewport()) removes all link listeners
        //    and disconnects observers; closures deref WeakRef and self-detach when collected.
        {
            mutationObservers.length = 0;
            const { doc, observers } = installDom();
            doc.adoptedStyleSheets = [];
            doc.head = new FakeElement('head');
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            Object.defineProperty(globalThis, 'MutationObserver', { value: FakeMutationObserver, configurable: true });
            const link = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link];

            const early = makeInlineCanvas({
                parentWidth: 478,
                hidden: true,
                computedStyle: { height: 'auto' },
                parentComputedStyle: { display: 'none' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(early.canvas, 480, false);
            assert.equal(link.listeners.get('load')?.length, 1);
            assert.equal(link.listeners.get('error')?.length, 1);
            assert.equal(observers.length, 1);
            assert.equal(mutationObservers.length, 1);

            platform.clearInlineCanvasStyle(early.canvas);
            platform.clearInlineCanvasStyle(early.canvas); // idempotent
            assert.equal(link.listeners.get('load')?.length, 0);
            assert.equal(link.listeners.get('error')?.length, 0);
            assert.equal(observers[0].disconnected, true);
            assert.equal(mutationObservers[0].disconnected, true);
            assert.equal(early.attributes.has('data-rune-fallback-height'), false);
            assert.equal(early.props.has('--rune-fallback-height'), false);

            // WeakRef collection triggers immediate self-detachment across link + observers.
            const refs = [];
            class ControllableWeakRef {
                constructor(target) { this._target = target; refs.push(this); }
                deref() { return this._target; }
                clear() { this._target = undefined; }
            }
            Object.defineProperty(globalThis, 'WeakRef', { value: ControllableWeakRef, configurable: true });
            try {
                mutationObservers.length = 0;
                const env = installDom();
                env.doc.adoptedStyleSheets = [];
                env.doc.head = new FakeElement('head');
                const gcLink = Object.assign(new FakeEventTarget(), { sheet: null });
                env.doc.querySelectorAll = () => [gcLink];
                const gcCanvas = makeInlineCanvas({
                    parentWidth: 478,
                    hidden: true,
                    computedStyle: { height: 'auto' },
                    rootNode: env.doc,
                    ownerDocument: env.doc,
                });
                platform.styleInlineCanvas(gcCanvas.canvas, 480, false);
                for (const r of refs) r.clear();
                mutationObservers[0].trigger([{ addedNodes: [] }]);
                assert.equal(mutationObservers[0].disconnected, true);
                assert.equal(env.observers[0].disconnected, true);
                assert.equal(gcLink.listeners.get('load')?.length, 0);
                assert.equal(gcLink.listeners.get('error')?.length, 0);
            } finally {
                Object.defineProperty(globalThis, 'WeakRef', { value: origWeakRef, configurable: true });
            }
        }

        // 5. Repeat styleInlineCanvas clears previous fallback & watchers before re-probing, and
        //    preserves any author-set inline height added in between.
        {
            const { doc } = installDom();
            const link = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: undefined, configurable: true });

            const repeat = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(repeat.canvas, 480, false);
            assert.equal(repeat.props.get('height'), '480px');
            assert.equal(link.listeners.get('load')?.length, 1);

            // Second call with new specHeight clears old watcher and updates fallback.
            platform.styleInlineCanvas(repeat.canvas, 320, false);
            assert.equal(repeat.props.get('height'), '320px');
            assert.equal(link.listeners.get('load')?.length, 1);

            // Second call after stylesheet sizes canvas drops old Rune fallback.
            repeat.state.stylesheetHeight = 600;
            platform.styleInlineCanvas(repeat.canvas, 320, false);
            assert.equal(repeat.props.has('height'), false);
            assert.equal(link.listeners.get('load')?.length, 0);

            // Author-set inline height between calls is preserved.
            const authorBetween = makeInlineCanvas({ parentWidth: 478 });
            platform.styleInlineCanvas(authorBetween.canvas, 480, false);
            authorBetween.canvas.style.setProperty('height', '275px');
            platform.styleInlineCanvas(authorBetween.canvas, 320, false);
            assert.equal(authorBetween.props.get('height'), '275px');
        }

        // 6. Late-inserted <style> / <link rel="stylesheet"> turning parent into stretching flex
        //    clears the fallback, and ignores Rune's own fallback <style>.
        {
            mutationObservers.length = 0;
            const { doc } = installDom();
            doc.adoptedStyleSheets = [];
            doc.head = new FakeElement('head');
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });
            Object.defineProperty(globalThis, 'MutationObserver', { value: FakeMutationObserver, configurable: true });

            const lateStyle = makeInlineCanvas({
                parentWidth: 478,
                parentComputedStyle: { display: 'block' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(lateStyle.canvas, 480, false);
            assert.equal(lateStyle.attributes.has('data-rune-fallback-height'), true);
            assert.equal(mutationObservers.length, 1);
            assert.deepEqual(mutationObservers[0].observed[0], { target: doc.head, options: { childList: true } });

            // Newly inserted <link rel="stylesheet"> without `.sheet` is tracked until `load`.
            const newLink = Object.assign(new FakeEventTarget(), {
                tagName: 'LINK',
                sheet: null,
                getAttribute: n => (n === 'rel' ? 'stylesheet' : null),
            });
            mutationObservers[0].trigger([{ addedNodes: [newLink] }]);
            assert.equal(lateStyle.attributes.has('data-rune-fallback-height'), true);
            assert.equal(newLink.listeners.get('load')?.length, 1);

            lateStyle.probes.length = 0;
            lateStyle.state.flexHeight = 640;
            inlineComputedStyles.set(lateStyle.canvas.parentElement, { display: 'flex', flexDirection: 'row' });
            newLink.sheet = {};
            newLink.dispatchEvent({ type: 'load' });
            assert.equal(lateStyle.attributes.has('data-rune-fallback-height'), false);
            assert.equal(lateStyle.probes.length, 0);
            assert.equal(mutationObservers[0].disconnected, true);

            // Newly inserted inline <style> triggers immediate non-destructive re-check.
            mutationObservers.length = 0;
            const lateTag = makeInlineCanvas({
                parentWidth: 478,
                parentComputedStyle: { display: 'block' },
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(lateTag.canvas, 480, false);
            lateTag.probes.length = 0;
            lateTag.state.flexHeight = 500;
            inlineComputedStyles.set(lateTag.canvas.parentElement, { display: 'flex', flexDirection: 'row' });
            const styleNode = new FakeElement('style');
            mutationObservers[0].trigger([{ addedNodes: [styleNode] }]);
            assert.equal(lateTag.attributes.has('data-rune-fallback-height'), false);
            assert.equal(lateTag.probes.length, 0);
            assert.equal(mutationObservers[0].disconnected, true);
        }

        // 7. Layered CSS: constructed sheet is prepended before existing author adoptedStyleSheets,
        //    <style> fallback is prepended before existing head children, and engines rejecting
        //    `@layer` (cssRules.length === 0) fall back to unlayered `:where(...)`.
        {
            const { doc } = installDom();
            const authorSheet = new FakeCSSStyleSheet();
            authorSheet.replaceSync('@layer utilities{.h-full{height:100%}}');
            doc.adoptedStyleSheets = [authorSheet];
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });

            const layered = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            platform.styleInlineCanvas(layered.canvas, 480, false);
            assert.equal(doc.adoptedStyleSheets.length, 2);
            assert.equal(
                doc.adoptedStyleSheets[0].cssText,
                '@layer rune-fallback{:where([data-rune-fallback-height]){height:var(--rune-fallback-height)}}',
            );
            assert.equal(doc.adoptedStyleSheets[1], authorSheet);

            // Rejecting `@layer` falls back to unlayered `:where(...)`.
            const env2 = installDom();
            env2.doc.adoptedStyleSheets = [];
            class LegacySheet extends FakeCSSStyleSheet {
                constructor() { super({ rejectLayer: true }); }
            }
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: LegacySheet, configurable: true });
            const legacy = makeInlineCanvas({ parentWidth: 478, rootNode: env2.doc, ownerDocument: env2.doc });
            platform.styleInlineCanvas(legacy.canvas, 480, false);
            assert.equal(
                env2.doc.adoptedStyleSheets[0].cssText,
                ':where([data-rune-fallback-height]){height:var(--rune-fallback-height)}',
            );

            // `<style>` fallback prepends before existing author `<style>`.
            const env3 = installDom();
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: undefined, configurable: true });
            const head = new FakeElement('head');
            Object.defineProperty(head, 'firstChild', { get: () => head.children[0] ?? null });
            const existingAuthor = new FakeElement('style');
            head.append(existingAuthor);
            env3.doc.head = head;
            env3.doc.createElement = tag => {
                const el = new FakeElement(tag);
                if (tag === 'style') el.sheet = { cssRules: [{}] };
                return el;
            };
            const prepended = makeInlineCanvas({ parentWidth: 478, rootNode: env3.doc, ownerDocument: env3.doc });
            platform.styleInlineCanvas(prepended.canvas, 480, false);
            assert.equal(head.children[0].hasAttribute('data-rune-fallback-sheet'), true);
            assert.equal(head.children[1], existingAuthor);
        }

        // 8. Grid `align-items: normal` does NOT count as stretch for `<canvas>`, while
        //    `align-items: stretch` DOES; collapsed rendered `0px` without computedStyleMap waits
        //    for reveal instead of treating `0px` as explicit authored height.
        {
            const { observers } = installDom();
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: undefined, configurable: true });

            const gridNormal = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', alignSelf: 'auto' },
                parentComputedStyle: { display: 'grid', alignItems: 'normal' },
            });
            platform.styleInlineCanvas(gridNormal.canvas, 480, false);
            assert.equal(gridNormal.props.get('height'), '480px');

            const gridStretch = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', alignSelf: 'auto' },
                parentComputedStyle: { display: 'grid', alignItems: 'stretch' },
            });
            platform.styleInlineCanvas(gridStretch.canvas, 480, false);
            assert.equal(gridStretch.props.has('height'), false);

            // Collapsed rendered `0px` (display !== 'none') without computedStyleMap: stays
            // unpinned while 0px, watches for expansion, then applies fallback once bare.
            const beforeObs = observers.length;
            const collapsedBare = makeInlineCanvas({
                parentWidth: 478,
                hidden: true,
                computedStyle: { display: 'block', height: '0px' },
                parentComputedStyle: { display: 'block' },
            });
            platform.styleInlineCanvas(collapsedBare.canvas, 480, false);
            assert.equal(collapsedBare.props.has('height'), false);
            assert.equal(observers.length, beforeObs + 1);
            collapsedBare.state.hidden = false;
            observers[beforeObs].trigger();
            assert.equal(collapsedBare.props.get('height'), '480px');

            // Collapsed rendered `0px` that expands into a stretching flex parent stays unpinned (zero attr writes).
            const beforeObs2 = observers.length;
            const collapsedSized = makeInlineCanvas({
                parentWidth: 478,
                hidden: true,
                computedStyle: { display: 'block', height: '0px' },
                parentComputedStyle: { display: 'block' },
            });
            platform.styleInlineCanvas(collapsedSized.canvas, 480, false);
            collapsedSized.probes.length = 0;
            collapsedSized.state.hidden = false;
            collapsedSized.state.flexHeight = 360;
            inlineComputedStyles.set(collapsedSized.canvas.parentElement, { display: 'flex', flexDirection: 'row' });
            observers[beforeObs2].trigger();
            assert.equal(collapsedSized.props.has('height'), false);
            assert.equal(collapsedSized.probes.length, 0);
            assert.equal(observers[beforeObs2].disconnected, true);

            // Collapsed rendered `0px` (no computedStyleMap) expanding into a stylesheet-sized height
            // in a block parent (360px vs 239px intrinsic) stays unpinned with zero attr writes.
            const beforeObs2b = observers.length;
            const collapsedSizedBlock = makeInlineCanvas({
                parentWidth: 478,
                hidden: true,
                computedStyle: { display: 'block', height: '0px' },
                parentComputedStyle: { display: 'block' },
            });
            platform.styleInlineCanvas(collapsedSizedBlock.canvas, 480, false);
            collapsedSizedBlock.probes.length = 0;
            collapsedSizedBlock.state.hidden = false;
            collapsedSizedBlock.state.stylesheetHeight = 360;
            observers[beforeObs2b].trigger();
            assert.equal(collapsedSizedBlock.props.has('height'), false);
            assert.equal(collapsedSizedBlock.probes.length, 0);
            assert.equal(observers[beforeObs2b].disconnected, true);

            // Explicit `height: 0px` under `display: none` is honored without installing a watcher.
            const beforeObs3 = observers.length;
            const hiddenExplicitZero = makeInlineCanvas({
                hidden: true,
                computedStyle: { display: 'none', height: '0px' },
            });
            platform.styleInlineCanvas(hiddenExplicitZero.canvas, 480, false);
            assert.equal(hiddenExplicitZero.props.has('height'), false);
            assert.equal(observers.length, beforeObs3);

            // Grid `align-self: normal` explicitly overrides parent `align-items: stretch`.
            const gridSelfNormal = makeInlineCanvas({
                hidden: true,
                computedStyle: { height: 'auto', alignSelf: 'normal' },
                parentComputedStyle: { display: 'grid', alignItems: 'stretch' },
            });
            platform.styleInlineCanvas(gridSelfNormal.canvas, 480, false);
            assert.equal(gridSelfNormal.props.get('height'), '480px');
        }

        // 9. Post-mount recovery never mutates width/height attributes across link load,
        //    MutationObserver, and ResizeObserver callbacks (even when fallback stays active).
        {
            mutationObservers.length = 0;
            const { doc, observers } = installDom();
            const head = new FakeElement('head');
            Object.defineProperty(head, 'firstChild', { get: () => head.children[0] ?? null });
            doc.head = head;
            doc.createElement = tag => {
                const el = new FakeElement(tag);
                if (tag === 'style') el.sheet = { cssRules: [{}] };
                return el;
            };
            const link = Object.assign(new FakeEventTarget(), { sheet: null });
            doc.querySelectorAll = () => [link];
            Object.defineProperty(globalThis, 'MutationObserver', { value: FakeMutationObserver, configurable: true });

            const parentRect = { width: 478, height: 480 };
            const parent = { getBoundingClientRect: () => parentRect };
            inlineComputedStyles.set(parent, { display: 'block', alignItems: 'normal' });
            const canvasRec = makeInlineCanvas({
                parentWidth: 478,
                attrs: { width: '956', height: '960' },
                parentElement: parent,
                rootNode: doc,
                ownerDocument: doc,
            });
            platform.styleInlineCanvas(canvasRec.canvas, 480, false);
            assert.equal(canvasRec.attributes.has('data-rune-fallback-height'), true);
            canvasRec.probes.length = 0;

            // Pending link load (non-height stylesheet): zero width/height mutations, listener detached.
            link.sheet = {};
            link.dispatchEvent({ type: 'load' });
            assert.equal(canvasRec.probes.length, 0);
            assert.equal(link.listeners.get('load')?.length ?? 0, 0);
            assert.equal(link.listeners.get('error')?.length ?? 0, 0);

            // Newly inserted <style> (non-height): zero width/height mutations.
            mutationObservers[0].trigger([{ addedNodes: [new FakeElement('style')] }]);
            assert.equal(canvasRec.probes.length, 0);

            // Parent ResizeObserver with unchanged size does not re-check or loop; changed height
            // re-checks without mutating width/height attributes.
            let attrReads = 0;
            const origGetAttr = canvasRec.canvas.getAttribute;
            canvasRec.canvas.getAttribute = n => { attrReads++; return origGetAttr(n); };
            for (let i = 0; i < 4; i++) observers[0].trigger();
            assert.equal(attrReads, 4); // only hasInlineFallback check, zero recheck/apply
            parentRect.height = 600;
            observers[0].trigger();
            assert.equal(canvasRec.probes.length, 0);
            platform.clearInlineCanvasStyle(canvasRec.canvas);
        }

        // 10. Cascade order prefers `<style data-rune-fallback-sheet>` before existing head nodes
        //     even when `CSSStyleSheet` exists; falls back to `ownerDocument.defaultView.CSSStyleSheet`
        //     when `<style>` is blocked by CSP (`sheet === null`).
        {
            const { doc } = installDom();
            const head = new FakeElement('head');
            Object.defineProperty(head, 'firstChild', { get: () => head.children[0] ?? null });
            head.querySelector = () => head.children.find(c => c.hasAttribute('data-rune-fallback-sheet')) ?? null;
            const existingLink = new FakeElement('link');
            const existingStyle = new FakeElement('style');
            head.append(existingLink, existingStyle);
            doc.head = head;
            doc.adoptedStyleSheets = [];
            doc.createElement = tag => {
                const el = new FakeElement(tag);
                if (tag === 'style') el.sheet = { cssRules: [{}] };
                return el;
            };
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: FakeCSSStyleSheet, configurable: true });

            const prefersStyle = makeInlineCanvas({ parentWidth: 478, rootNode: doc, ownerDocument: doc });
            platform.styleInlineCanvas(prefersStyle.canvas, 480, false);
            assert.equal(head.children[0].hasAttribute('data-rune-fallback-sheet'), true);
            assert.equal(head.children[1], existingLink);
            assert.equal(doc.adoptedStyleSheets.length, 0, 'must prefer <style> over adoptedStyleSheets');

            // CSP blocks <style> inside an iframe -> prepends ownerDocument.defaultView.CSSStyleSheet.
            let outerCalls = 0;
            class OuterSheet extends FakeCSSStyleSheet { constructor() { super(); outerCalls++; } }
            class IframeSheet extends FakeCSSStyleSheet {}
            Object.defineProperty(globalThis, 'CSSStyleSheet', { value: OuterSheet, configurable: true });
            const iframeHead = new FakeElement('head');
            const existingIframeSheet = new IframeSheet();
            const iframeDoc = {
                head: iframeHead,
                adoptedStyleSheets: [existingIframeSheet],
                defaultView: { CSSStyleSheet: IframeSheet },
                createElement: tag => {
                    const el = new FakeElement(tag);
                    if (tag === 'style') el.sheet = null;
                    return el;
                },
            };
            const inIframe = makeInlineCanvas({ parentWidth: 478, rootNode: iframeDoc, ownerDocument: iframeDoc });
            platform.styleInlineCanvas(inIframe.canvas, 480, false);
            assert.equal(iframeHead.children.length, 0);
            assert.equal(outerCalls, 0);
            assert.equal(iframeDoc.adoptedStyleSheets.length, 2);
            assert.equal(iframeDoc.adoptedStyleSheets[0] instanceof IframeSheet, true);
            assert.equal(iframeDoc.adoptedStyleSheets[1], existingIframeSheet);
        }

        // 11. Percentage min-height resolves against parent content-box height (not border-box),
        //     and is unresolved when parent computed height is `auto`.
        {
            installDom();
            // Parent: 480 px border-box with 40 px top + 40 px bottom padding -> 400 px content-box.
            // 50% of 400 = 200 px (not 240 px), so before=240 is NOT clamped and must not expand.
            const notClamped = makeInlineCanvas({
                parentWidth: 400,
                stylesheetHeight: 240,
                minHeightAutoMax: 280,
                computedStyle: { minHeight: '50%' },
                parentRect: { width: 400, height: 480 },
                parentComputedStyle: { paddingTop: '40px', paddingBottom: '40px' },
            });
            platform.styleInlineCanvas(notClamped.canvas, 480, false);
            assert.equal(notClamped.props.has('height'), false);
            assert.equal(notClamped.probes.some(p => p.op === 'set' && p.name === 'height' && Number(p.value) > 1), false);

            // Same parent with before=200 bare canvas (300 px wide -> 150 px intrinsic clamped to 200):
            // 200 >= 199.5 triggers modest upward probe and applies fallback.
            const clampedAtContent = makeInlineCanvas({
                parentWidth: 300,
                minHeight: 200,
                computedStyle: { minHeight: '50%' },
                parentRect: { width: 400, height: 480 },
                parentComputedStyle: { paddingTop: '40px', paddingBottom: '40px' },
            });
            platform.styleInlineCanvas(clampedAtContent.canvas, 480, false);
            assert.equal(clampedAtContent.props.get('height'), '480px');

            // Parent with indefinite `height: auto` via computedStyleMap -> 50% unresolved (no grow probe).
            const autoParent = {
                getBoundingClientRect: () => ({ width: 400, height: 480 }),
                computedStyleMap: () => ({ get: n => (n === 'height' ? 'auto' : null) }),
            };
            inlineComputedStyles.set(autoParent, { paddingTop: '40px', paddingBottom: '40px' });
            const indefinitePct = makeInlineCanvas({
                parentWidth: 400,
                stylesheetHeight: 200,
                minHeightAutoMax: 240,
                computedStyle: { minHeight: '50%' },
                parentElement: autoParent,
            });
            platform.styleInlineCanvas(indefinitePct.canvas, 480, false);
            assert.equal(indefinitePct.props.has('height'), false);
            assert.equal(indefinitePct.probes.some(p => p.op === 'set' && p.name === 'height' && Number(p.value) > 1), false);
        }
    } finally {
        if (origSheet === undefined) delete globalThis.CSSStyleSheet;
        else Object.defineProperty(globalThis, 'CSSStyleSheet', { value: origSheet, configurable: true });
        if (origShadow === undefined) delete globalThis.ShadowRoot;
        else Object.defineProperty(globalThis, 'ShadowRoot', { value: origShadow, configurable: true });
        if (origMutation === undefined) delete globalThis.MutationObserver;
        else Object.defineProperty(globalThis, 'MutationObserver', { value: origMutation, configurable: true });
        Object.defineProperty(globalThis, 'WeakRef', { value: origWeakRef, configurable: true });
    }
});

test('readClipboard and pngBytes transcode non-PNG raster images via createImageBitmap and prefer PNG when present', async () => {
    const origNav = globalThis.navigator;
    const origCreateBitmap = globalThis.createImageBitmap;
    const origOffscreen = globalThis.OffscreenCanvas;
    try {
        let bitmapCalls = 0;
        let closedCount = 0;
        let nextDim = [2, 1];
        const rgba = new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255]);
        Object.defineProperty(globalThis, 'createImageBitmap', {
            value: async () => {
                bitmapCalls++;
                return { width: nextDim[0], height: nextDim[1], close() { closedCount++; } };
            },
            configurable: true,
        });
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class FakeOffscreenCanvas {
                constructor(w, h) { this.width = w; this.height = h; }
                getContext() {
                    return {
                        drawImage() {},
                        getImageData: () => ({ data: rgba }),
                    };
                }
            },
            configurable: true,
        });

        Object.defineProperty(globalThis, 'navigator', {
            value: {
                clipboard: {
                    async read() {
                        return [{
                            types: ['image/webp'],
                            async getType(t) {
                                assert.equal(t, 'image/webp');
                                return new Blob([new Uint8Array([1, 2, 3])], { type: 'image/webp' });
                            },
                        }];
                    },
                },
            },
            configurable: true,
        });
        const webpRes = await platform.readClipboard(true, true, 1024 * 1024);
        assert.ok(webpRes.png instanceof Uint8Array);
        const dec = await decodeTestPng(webpRes.png);
        assert.equal(dec.width, 2);
        assert.equal(dec.height, 1);
        assert.deepEqual(dec.rgba, rgba);
        assert.equal(bitmapCalls, 1);
        assert.equal(closedCount, 1);

        const rawPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 7, 8, 9]);
        Object.defineProperty(globalThis, 'navigator', {
            value: {
                clipboard: {
                    async read() {
                        return [{
                            types: ['image/jpeg', 'image/png'],
                            async getType(t) {
                                assert.equal(t, 'image/png');
                                return new Blob([rawPng], { type: 'image/png' });
                            },
                        }];
                    },
                },
            },
            configurable: true,
        });
        const pngRes = await platform.readClipboard(true, true, 1024 * 1024);
        assert.deepEqual(pngRes.png, rawPng);
        assert.equal(bitmapCalls, 1, 'PNG fast path must not invoke createImageBitmap');

        assert.equal(await platform.pngBytes(new Blob(['<svg/>'], { type: 'image/svg+xml' }), 1024), undefined);
        nextDim = [9000, 9000];
        assert.equal(await platform.pngBytes(new Blob([new Uint8Array([0xff, 0xd8])], { type: 'image/jpeg' }), 1024 * 1024), undefined);
        assert.equal(closedCount, 2);
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        Object.defineProperty(globalThis, 'createImageBitmap', { value: origCreateBitmap, configurable: true });
        Object.defineProperty(globalThis, 'OffscreenCanvas', { value: origOffscreen, configurable: true });
    }
});
function installClipboardDom({ execResult = true, execError = null } = {}) {
    const dom = installDom();
    const { doc, body } = dom;
    const focusCalls = [];
    const execCalls = [];
    const createdFields = [];
    const ranges = [];
    const selection = {
        get rangeCount() { return ranges.length; },
        getRangeAt(i) { return ranges[i]; },
        removeAllRanges() { ranges.length = 0; },
        addRange(r) { ranges.push(r); },
    };

    const enhanceEl = (el) => {
        el.value = '';
        el.readOnly = false;
        el.tabIndex = 0;
        el.selectionStart = 0;
        el.selectionEnd = 0;
        el.selectionDirection = 'forward';
        el.selected = false;
        el.focus = (opts) => {
            focusCalls.push({ el, opts });
            doc.activeElement = el;
        };
        el.select = () => {
            el.selected = true;
            el.selectionStart = 0;
            el.selectionEnd = String(el.value).length;
            el.selectionDirection = 'forward';
            doc.activeElement = el;
        };
        el.setSelectionRange = (start, end, dir = 'forward') => {
            el.selectionStart = start;
            el.selectionEnd = end;
            el.selectionDirection = dir;
        };
        return el;
    };

    const origCreate = doc.createElement;
    doc.createElement = (tag) => {
        const el = enhanceEl(origCreate(tag));
        if (tag.toLowerCase() === 'textarea') createdFields.push(el);
        return el;
    };
    doc.activeElement = body;
    doc.getSelection = () => selection;
    doc.execCommand = (cmd) => {
        const active = doc.activeElement;
        execCalls.push({
            cmd,
            active,
            inBody: body.children.includes(active),
            value: active?.value,
            readOnly: active?.readOnly,
            selectionStart: active?.selectionStart,
            selectionEnd: active?.selectionEnd,
            ariaHidden: active?.getAttribute?.('aria-hidden'),
            hasMarker: active?.hasAttribute?.('data-rune-clipboard'),
        });
        if (execError) throw execError;
        return typeof execResult === 'function' ? execResult(cmd, active) : execResult;
    };
    return { ...dom, focusCalls, execCalls, createdFields, ranges, selection, enhanceEl };
}

test('writeClipboard falls back synchronously when navigator.clipboard is absent, preserving focus and selection', async () => {
    const origNav = globalThis.navigator;
    try {
        const { doc, body, focusCalls, execCalls, createdFields, ranges } = installClipboardDom();
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        doc.activeElement = canvas;

        const savedRange = {
            id: 'r1',
            cloneRange() { return { id: 'r1-clone', cloneRange: this.cloneRange }; },
        };
        ranges.push(savedRange);

        Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true });

        // Must invoke execCommand('copy') synchronously before the returned promise yields,
        // so user activation is still active in browsers without navigator.clipboard.
        const promise = platform.writeClipboard('hello fallback', '', new Uint8Array());
        assert.equal(execCalls.length, 1, 'fallback must execute synchronously inside the gesture');
        assert.equal(execCalls[0].cmd, 'copy');
        assert.equal(execCalls[0].inBody, true);
        assert.equal(execCalls[0].value, 'hello fallback');
        assert.equal(execCalls[0].readOnly, true);
        assert.equal(execCalls[0].selectionStart, 0);
        assert.equal(execCalls[0].selectionEnd, 'hello fallback'.length);
        assert.equal(execCalls[0].ariaHidden, 'true');
        assert.equal(execCalls[0].hasMarker, true);
        await promise;

        assert.equal(body.children.includes(createdFields[0]), false, 'temporary textarea must be removed');
        assert.equal(doc.activeElement, canvas, 'previously focused element must be restored');
        assert.deepEqual(focusCalls.at(-1), { el: canvas, opts: { preventScroll: true } });
        assert.deepEqual(ranges.map(r => r.id), ['r1-clone']);

        // Rich copy with plain text degrades to plain text when navigator.clipboard is missing.
        execCalls.length = 0;
        await platform.writeClipboard('plain degraded', '<b>plain degraded</b>', new Uint8Array([1, 2, 3]));
        assert.equal(execCalls.length, 1);
        assert.equal(execCalls[0].value, 'plain degraded');

        // Image-only or HTML-only copy without plain text rejects without touching the DOM.
        execCalls.length = 0;
        const fieldsBefore = createdFields.length;
        await assert.rejects(
            platform.writeClipboard('', '', new Uint8Array([0x89, 0x50, 0x4e, 0x47])),
            /HTTPS/,
        );
        await assert.rejects(
            platform.writeClipboard('', '<b>html only</b>', new Uint8Array()),
            /HTTPS/,
        );
        assert.equal(execCalls.length, 0);
        assert.equal(createdFields.length, fieldsBefore);
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
    }
});

test('writeClipboard preserves text-control selection when restoring focus after legacy fallback', async () => {
    const origNav = globalThis.navigator;
    try {
        const { doc, body, execCalls } = installClipboardDom();
        const input = doc.createElement('input');
        input.value = 'abcdef';
        input.setSelectionRange(1, 4, 'backward');
        const origFocus = input.focus;
        // Simulate a browser that collapses control selection to 0 on refocus.
        input.focus = (opts) => {
            origFocus(opts);
            input.selectionStart = 0;
            input.selectionEnd = 0;
            input.selectionDirection = 'forward';
        };
        body.append(input);
        doc.activeElement = input;

        Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true });
        await platform.writeClipboard('copied text', '', new Uint8Array());

        assert.equal(execCalls.length, 1);
        assert.equal(doc.activeElement, input);
        assert.equal(input.selectionStart, 1);
        assert.equal(input.selectionEnd, 4);
        assert.equal(input.selectionDirection, 'backward');
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
    }
});

test('writeClipboard keeps async Clipboard API first, degrades rejected writes to plain text, and cleans up on refusal', async () => {
    const origNav = globalThis.navigator;
    const origCI = globalThis.ClipboardItem;
    try {
        class FakeClipboardItem {
            constructor(forms) { this.forms = forms; }
        }
        Object.defineProperty(globalThis, 'ClipboardItem', { value: FakeClipboardItem, configurable: true });

        // 1. Async writeText success never touches the DOM fallback.
        {
            const { execCalls } = installClipboardDom();
            const written = [];
            Object.defineProperty(globalThis, 'navigator', {
                value: { clipboard: { writeText: async (t) => { written.push(t); } } },
                configurable: true,
            });
            await platform.writeClipboard('modern plain', '', new Uint8Array());
            assert.deepEqual(written, ['modern plain']);
            assert.equal(execCalls.length, 0);
        }

        // 2. Async write success for rich content never touches writeText or DOM fallback.
        {
            const { execCalls } = installClipboardDom();
            let writeItems = null;
            let writeTextCalled = false;
            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        write: async (items) => { writeItems = items; },
                        writeText: async () => { writeTextCalled = true; },
                    },
                },
                configurable: true,
            });
            await platform.writeClipboard('hi', '<b>hi</b>', new Uint8Array([1, 2]));
            assert.equal(writeItems.length, 1);
            assert.ok(writeItems[0].forms['text/plain'] instanceof Blob);
            assert.ok(writeItems[0].forms['text/html'] instanceof Blob);
            assert.ok(writeItems[0].forms['image/png'] instanceof Blob);
            assert.equal(writeTextCalled, false);
            assert.equal(execCalls.length, 0);
        }

        // 3. Rejected async writeText falls back to temporary textarea copy.
        {
            const { doc, body, execCalls, createdFields } = installClipboardDom();
            const btn = doc.createElement('button');
            body.append(btn);
            doc.activeElement = btn;
            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        writeText: () => Promise.reject(Object.assign(new Error('denied'), { name: 'NotAllowedError' })),
                    },
                },
                configurable: true,
            });
            await platform.writeClipboard('after reject', '', new Uint8Array());
            assert.equal(execCalls.length, 1);
            assert.equal(execCalls[0].value, 'after reject');
            assert.equal(body.children.includes(createdFields[0]), false);
            assert.equal(doc.activeElement, btn);
        }

        // 4. Rich write rejected with NotAllowedError skips redundant writeText and degrades directly to DOM fallback.
        {
            const { execCalls } = installClipboardDom();
            let writeTextCalled = false;
            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        write: () => Promise.reject(Object.assign(new Error('denied'), { name: 'NotAllowedError' })),
                        writeText: async () => { writeTextCalled = true; },
                    },
                },
                configurable: true,
            });
            await platform.writeClipboard('rich denied', '<i>rich denied</i>', new Uint8Array());
            assert.equal(writeTextCalled, false);
            assert.equal(execCalls.length, 1);
            assert.equal(execCalls[0].value, 'rich denied');
        }

        // 5. Rich write rejected with non-permission error tries writeText first, then falls back if writeText rejects too.
        {
            const { execCalls } = installClipboardDom();
            const written = [];
            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        write: () => Promise.reject(Object.assign(new Error('unsupported mime'), { name: 'DataError' })),
                        writeText: async (t) => { written.push(t); },
                    },
                },
                configurable: true,
            });
            await platform.writeClipboard('mime fallback', '<p>mime fallback</p>', new Uint8Array());
            assert.deepEqual(written, ['mime fallback']);
            assert.equal(execCalls.length, 0);

            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        write: () => Promise.reject(Object.assign(new Error('unsupported mime'), { name: 'DataError' })),
                        writeText: () => Promise.reject(new Error('writeText rejected too')),
                    },
                },
                configurable: true,
            });
            await platform.writeClipboard('double fallback', '<p>double fallback</p>', new Uint8Array());
            assert.equal(execCalls.length, 1);
            assert.equal(execCalls[0].value, 'double fallback');
        }

        // 6. Image-only rich write rejected by clipboard.write rethrows without falling back to empty plain text.
        {
            const { execCalls } = installClipboardDom();
            let writeTextCalled = false;
            Object.defineProperty(globalThis, 'navigator', {
                value: {
                    clipboard: {
                        write: () => Promise.reject(new Error('image denied')),
                        writeText: async () => { writeTextCalled = true; },
                    },
                },
                configurable: true,
            });
            await assert.rejects(
                platform.writeClipboard('', '', new Uint8Array([0x89, 0x50, 0x4e, 0x47])),
                /image denied/,
            );
            assert.equal(writeTextCalled, false);
            assert.equal(execCalls.length, 0);
        }

        // 7. Refused execCommand('copy') (false or throw) rejects while still removing the temporary textarea
        //    and restoring focus and document selection.
        for (const mode of [{ execResult: false }, { execError: new Error('execCommand blocked') }]) {
            const { doc, body, createdFields, ranges } = installClipboardDom(mode);
            const canvas = doc.createElement('canvas');
            body.append(canvas);
            doc.activeElement = canvas;
            ranges.push({ id: 'keep', cloneRange() { return { id: 'keep-clone', cloneRange: this.cloneRange }; } });

            Object.defineProperty(globalThis, 'navigator', {
                value: { clipboard: { writeText: () => Promise.reject(new Error('NotAllowedError')) } },
                configurable: true,
            });
            await assert.rejects(
                platform.writeClipboard('cannot copy', '', new Uint8Array()),
                mode.execError ? /execCommand blocked/ : /Clipboard copy failed/,
            );
            assert.equal(createdFields.length, 1);
            assert.equal(body.children.includes(createdFields[0]), false, 'textarea must be removed on failure');
            assert.equal(doc.activeElement, canvas, 'focus must be restored on failure');
            assert.deepEqual(ranges.map(r => r.id), ['keep-clone'], 'selection must be restored on failure');
        }
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        Object.defineProperty(globalThis, 'ClipboardItem', { value: origCI, configurable: true });
    }
});

test('printPdf, printHtml, and printRgbaPages mount hidden iframe, invoke print, and clean up', () => {
    const origDocumentDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const origURLDesc = Object.getOwnPropertyDescriptor(globalThis, 'URL');
    const origSetTimeoutDesc = Object.getOwnPropertyDescriptor(globalThis, 'setTimeout');
    try {
        const body = new FakeElement('body');
        const createdIframes = [];
        const revoked = [];
        let blobUrlCounter = 0;

        class FakeIframe extends FakeElement {
            constructor() {
                super('iframe');
                this.listeners = new Map();
                this.printed = 0;
                this.focused = 0;
                this.winListeners = new Map();
                this.contentWindow = {
                    focus: () => { this.focused += 1; },
                    print: () => { this.printed += 1; },
                    addEventListener: (name, fn) => {
                        this.winListeners.set(name, fn);
                    },
                };
            }
            addEventListener(name, fn) {
                this.listeners.set(name, fn);
            }
            fireLoad() {
                const fn = this.listeners.get('load');
                if (fn) fn();
            }
            fireAfterPrint() {
                const fn = this.winListeners.get('afterprint');
                if (fn) fn();
            }
        }

        const doc = {
            body,
            createElement(tag) {
                if (tag === 'iframe') {
                    const f = new FakeIframe();
                    createdIframes.push(f);
                    return f;
                }
                if (tag === 'canvas') {
                    return {
                        width: 0,
                        height: 0,
                        getContext() {
                            return {
                                putImageData() {},
                            };
                        },
                        toDataURL() {
                            return 'data:image/png;base64,AA==';
                        },
                    };
                }
                return new FakeElement(tag);
            },
        };

        Object.defineProperty(globalThis, 'document', { value: doc, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'setTimeout', { value: () => 1, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'URL', {
            value: {
                createObjectURL(blob) {
                    blobUrlCounter += 1;
                    return `blob:print-${blobUrlCounter}-${blob.type}`;
                },
                revokeObjectURL(url) {
                    revoked.push(url);
                },
            },
            configurable: true,
            writable: true,
        });

        // 1. printPdf
        const pdfOk = platform.printPdf(new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x34]), 'Recovery Codes');
        assert.equal(pdfOk, true);
        assert.equal(createdIframes.length, 1);
        const pdfFrame = createdIframes[0];
        assert.equal(pdfFrame.getAttribute('title'), 'Recovery Codes');
        assert.match(pdfFrame.src, /^blob:print-1-application\/pdf$/);
        pdfFrame.fireLoad();
        assert.equal(pdfFrame.focused, 1);
        assert.equal(pdfFrame.printed, 1);
        pdfFrame.fireAfterPrint();
        assert.equal(body.children.includes(pdfFrame), false);
        assert.deepEqual(revoked, ['blob:print-1-application/pdf']);

        // 2. printHtml
        const htmlOk = platform.printHtml('<html><body><p>Codes</p></body></html>');
        assert.equal(htmlOk, true);
        assert.equal(createdIframes.length, 2);
        const htmlFrame = createdIframes[1];
        assert.match(htmlFrame.srcdoc, /<p>Codes<\/p>/);
        htmlFrame.fireLoad();
        assert.equal(htmlFrame.printed, 1);
        htmlFrame.fireAfterPrint();
        assert.equal(body.children.includes(htmlFrame), false);

        // 3. printRgbaPages
        const dims = new Uint32Array([2, 2, 1, 1]);
        const buffers = [new Uint8Array(16).fill(255), new Uint8Array(4).fill(128)];
        const pagesOk = platform.printRgbaPages(dims, buffers, '@page { size: 612pt 792pt; }', 'Pages');
        assert.equal(pagesOk, true);
        assert.equal(createdIframes.length, 3);
        const pagesFrame = createdIframes[2];
        assert.match(pagesFrame.srcdoc, /<html lang="en">/);
        assert.match(pagesFrame.srcdoc, /<title>Pages<\/title>/);
        assert.equal((pagesFrame.srcdoc.match(/class="rune-print-page"/g) || []).length, 2);
        pagesFrame.fireLoad();
        assert.equal(pagesFrame.printed, 1);
        pagesFrame.fireAfterPrint();
        assert.equal(body.children.includes(pagesFrame), false);
    } finally {
        if (origDocumentDesc) Object.defineProperty(globalThis, 'document', origDocumentDesc);
        else delete globalThis.document;
        if (origURLDesc) Object.defineProperty(globalThis, 'URL', origURLDesc);
        else delete globalThis.URL;
        if (origSetTimeoutDesc) Object.defineProperty(globalThis, 'setTimeout', origSetTimeoutDesc);
        else delete globalThis.setTimeout;
    }
});

test('objectUrl and writeClipboard copy SharedArrayBuffer-backed views before constructing Blob', async () => {
    const origBlobDesc = Object.getOwnPropertyDescriptor(globalThis, 'Blob');
    const origURLDesc = Object.getOwnPropertyDescriptor(globalThis, 'URL');
    const origNavDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const origCIDesc = Object.getOwnPropertyDescriptor(globalThis, 'ClipboardItem');
    const OrigBlob = globalThis.Blob;
    // Node's built-in Blob accepts SharedArrayBuffer-backed views, whereas browsers enforce the
    // WebIDL File API requirement and throw TypeError (threaded wasm linear memory).
    class StrictBlob extends OrigBlob {
        constructor(parts = [], options) {
            for (const part of parts) {
                if (
                    part instanceof SharedArrayBuffer ||
                    (ArrayBuffer.isView(part) && part.buffer instanceof SharedArrayBuffer)
                ) {
                    throw new TypeError(
                        "Failed to construct 'Blob': The provided ArrayBufferView value must not be shared.",
                    );
                }
            }
            super(parts, options);
        }
    }
    try {
        Object.defineProperty(globalThis, 'Blob', { value: StrictBlob, configurable: true, writable: true });

        // Non-zero byteOffset subview over SharedArrayBuffer, matching wasm-bindgen `&[u8]` views.
        const sab = new SharedArrayBuffer(12);
        const full = new Uint8Array(sab);
        full.set([0xde, 0xad, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0xbe, 0xef]);
        const pngView = new Uint8Array(sab, 2, 8);
        const expected = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

        const createdBlobs = [];
        Object.defineProperty(globalThis, 'URL', {
            value: {
                createObjectURL(blob) {
                    createdBlobs.push(blob);
                    return `blob:cursor-${createdBlobs.length}`;
                },
                revokeObjectURL() {},
            },
            configurable: true,
            writable: true,
        });

        const url = platform.objectUrl(pngView, 'image/png');
        assert.equal(url, 'blob:cursor-1');
        assert.equal(createdBlobs.length, 1);
        assert.equal(createdBlobs[0].type, 'image/png');
        assert.deepEqual([...new Uint8Array(await createdBlobs[0].arrayBuffer())], expected);

        let writtenItems = null;
        class FakeClipboardItem {
            constructor(forms) {
                this.forms = forms;
            }
        }
        Object.defineProperty(globalThis, 'ClipboardItem', {
            value: FakeClipboardItem,
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'navigator', {
            value: {
                clipboard: {
                    write: async (items) => { writtenItems = items; },
                },
            },
            configurable: true,
            writable: true,
        });

        await platform.writeClipboard('', '', pngView);
        assert.equal(writtenItems.length, 1);
        assert.equal(writtenItems[0].forms['image/png'].type, 'image/png');
        assert.deepEqual(
            [...new Uint8Array(await writtenItems[0].forms['image/png'].arrayBuffer())],
            expected,
        );
    } finally {
        if (origBlobDesc) Object.defineProperty(globalThis, 'Blob', origBlobDesc);
        else delete globalThis.Blob;
        if (origURLDesc) Object.defineProperty(globalThis, 'URL', origURLDesc);
        else delete globalThis.URL;
        if (origNavDesc) Object.defineProperty(globalThis, 'navigator', origNavDesc);
        else delete globalThis.navigator;
        if (origCIDesc) Object.defineProperty(globalThis, 'ClipboardItem', origCIDesc);
        else delete globalThis.ClipboardItem;
    }
});

test('fetchBytes enforces Content-Length preflight, streaming byte cap, timeout, external abort, and normal streaming', async () => {
    assert.equal(platform.DEFAULT_MAX_FETCH_BYTES, 64 * 1024 * 1024);
    assert.equal(platform.DEFAULT_FETCH_TIMEOUT_MS, 30_000);

    const origFetchDesc = Object.getOwnPropertyDescriptor(globalThis, 'fetch');
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const makeStreamResp = ({ ok = true, status = 200, headers = {}, chunks = [], stallAfter = -1 } = {}) => {
        const headerMap = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
        let getReaderCalls = 0;
        let bodyCancelCalls = 0;
        let readerCancelCalls = 0;
        let pulledChunks = 0;
        let lockReleased = false;
        const body = {
            async cancel() { bodyCancelCalls += 1; },
            getReader() {
                getReaderCalls += 1;
                let i = 0;
                let cancelled = false;
                return {
                    async read() {
                        if (cancelled) return { done: true, value: undefined };
                        if (stallAfter >= 0 && i === stallAfter) return new Promise(() => {});
                        if (i >= chunks.length) return { done: true, value: undefined };
                        const value = chunks[i++];
                        pulledChunks += 1;
                        return { done: false, value };
                    },
                    async cancel() { cancelled = true; readerCancelCalls += 1; },
                    releaseLock() { lockReleased = true; },
                };
            },
        };
        return {
            response: {
                ok,
                status,
                headers: { get: (n) => headerMap.get(n.toLowerCase()) ?? null },
                body,
                async arrayBuffer() { throw new Error('arrayBuffer must not be called when body stream exists'); },
            },
            stats: () => ({ getReaderCalls, bodyCancelCalls, readerCancelCalls, pulledChunks, lockReleased }),
        };
    };

    try {
        Object.defineProperty(globalThis, 'document', {
            value: { baseURI: 'https://example.test/app/' },
            configurable: true,
            writable: true,
        });

        // 1. Clean multi-chunk normal fetch.
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => makeStreamResp({
                headers: { 'content-length': '6' },
                chunks: [new Uint8Array([10, 20]), new Uint8Array([30, 40, 50, 60])],
            }).response,
            configurable: true,
            writable: true,
        });
        const okBytes = await platform.fetchBytes('fonts/ui.woff2', 6, 5000);
        assert.deepEqual([...okBytes], [10, 20, 30, 40, 50, 60]);

        // 2. Content-Length preflight rejection before reading body.
        let clSignal = null;
        const clMock = makeStreamResp({
            headers: { 'content-length': '100' },
            chunks: [new Uint8Array(100)],
        });
        Object.defineProperty(globalThis, 'fetch', {
            value: async (_url, init) => { clSignal = init?.signal; return clMock.response; },
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/huge.woff2', 32, 5000),
            (err) => err.runeLimit === true && /32 bytes/.test(err.message),
        );
        assert.equal(clMock.stats().getReaderCalls, 0);
        assert.equal(clMock.stats().bodyCancelCalls, 1);
        assert.equal(clSignal.aborted, true);

        // 3. Chunked stream without Content-Length exceeding byte cap mid-stream.
        let streamSignal = null;
        const chunkMock = makeStreamResp({
            chunks: [new Uint8Array(5), new Uint8Array(5), new Uint8Array(5), new Uint8Array(5)],
        });
        Object.defineProperty(globalThis, 'fetch', {
            value: async (_url, init) => { streamSignal = init?.signal; return chunkMock.response; },
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/chunked.woff2', 12, 5000),
            (err) => err.runeLimit === true && /12 bytes/.test(err.message),
        );
        assert.equal(chunkMock.stats().pulledChunks, 3);
        assert.equal(chunkMock.stats().readerCancelCalls, 1);
        assert.equal(chunkMock.stats().lockReleased, true);
        assert.equal(streamSignal.aborted, true);

        // 4. Timeout aborts stalled stream mid-body.
        let timeoutSignal = null;
        const stallMock = makeStreamResp({
            chunks: [new Uint8Array(2), new Uint8Array(2)],
            stallAfter: 1,
        });
        Object.defineProperty(globalThis, 'fetch', {
            value: async (_url, init) => { timeoutSignal = init?.signal; return stallMock.response; },
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/stalled.woff2', 1024, 25),
            (err) => err.name === 'TimeoutError' && /timed out/.test(err.message),
        );
        assert.equal(timeoutSignal.aborted, true);
        assert.ok(stallMock.stats().readerCancelCalls >= 1);
        assert.equal(stallMock.stats().lockReleased, true);

        // 5. External AbortSignal cancels in-flight fetch.
        let extSignalSeen = null;
        const ext = new AbortController();
        Object.defineProperty(globalThis, 'fetch', {
            value: (_url, init) => { extSignalSeen = init?.signal; return new Promise(() => {}); },
            configurable: true,
            writable: true,
        });
        const pending = platform.fetchBytes('fonts/cancelled.woff2', 1024, 5000, ext.signal);
        ext.abort();
        await assert.rejects(() => pending, (err) => err.name === 'AbortError');
        assert.equal(extSignalSeen.aborted, true);

        // 6. Stalled reader.cancel() / body.cancel() never hang timeout or external abort.
        const makeStuckCancelResp = ({ ok = true, status = 200, headers = {} } = {}) => {
            const headerMap = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
            let bodyCancelCalls = 0;
            let readerCancelCalls = 0;
            let lockReleased = false;
            return {
                response: {
                    ok,
                    status,
                    headers: { get: (n) => headerMap.get(n.toLowerCase()) ?? null },
                    body: {
                        cancel() { bodyCancelCalls += 1; return new Promise(() => {}); },
                        getReader() {
                            return {
                                read() { return new Promise(() => {}); },
                                cancel() { readerCancelCalls += 1; return new Promise(() => {}); },
                                releaseLock() { lockReleased = true; },
                            };
                        },
                    },
                },
                stats: () => ({ bodyCancelCalls, readerCancelCalls, lockReleased }),
            };
        };

        const stuckTimeout = makeStuckCancelResp();
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => stuckTimeout.response,
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/stuck-cancel-timeout.woff2', 1024, 25),
            (err) => err.name === 'TimeoutError',
        );
        assert.equal(stuckTimeout.stats().readerCancelCalls, 1);
        assert.equal(stuckTimeout.stats().lockReleased, true);

        const stuckAbort = makeStuckCancelResp();
        const ext2 = new AbortController();
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => stuckAbort.response,
            configurable: true,
            writable: true,
        });
        const pendingStuck = platform.fetchBytes('fonts/stuck-cancel-abort.woff2', 1024, 5000, ext2.signal);
        setTimeout(() => ext2.abort(), 10);
        await assert.rejects(() => pendingStuck, (err) => err.name === 'AbortError');
        assert.equal(stuckAbort.stats().readerCancelCalls, 1);
        assert.equal(stuckAbort.stats().lockReleased, true);

        const stuckHttp = makeStuckCancelResp({ ok: false, status: 500 });
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => stuckHttp.response,
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/stuck-http.woff2', 1024, 25),
            (err) => err.name === 'TimeoutError',
        );
        assert.equal(stuckHttp.stats().bodyCancelCalls, 1);

        const stuckHuge = makeStuckCancelResp({ headers: { 'content-length': '9999' } });
        let hugeSignal = null;
        Object.defineProperty(globalThis, 'fetch', {
            value: async (_u, init) => { hugeSignal = init?.signal; return stuckHuge.response; },
            configurable: true,
            writable: true,
        });
        await assert.rejects(
            () => platform.fetchBytes('fonts/stuck-huge.woff2', 32, 25),
            (err) => err.name === 'TimeoutError',
        );
        assert.equal(stuckHuge.stats().bodyCancelCalls, 1);
        assert.equal(hugeSignal.aborted, true);
    } finally {
        if (origFetchDesc) Object.defineProperty(globalThis, 'fetch', origFetchDesc);
        else delete globalThis.fetch;
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
    }
});

test('fetchBytes rejects with abort reason on real ReadableStream instead of returning truncated bytes', async () => {
    const origFetchDesc = Object.getOwnPropertyDescriptor(globalThis, 'fetch');
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
        Object.defineProperty(globalThis, 'document', {
            value: { baseURI: 'https://example.test/app/' },
            configurable: true,
            writable: true,
        });
        let pulls = 0;
        let cancelReason = null;
        let onSecondPull;
        const secondPull = new Promise((resolve) => { onSecondPull = resolve; });
        const stream = new ReadableStream({
            pull(ctrl) {
                pulls += 1;
                if (pulls === 1) {
                    ctrl.enqueue(new Uint8Array([1, 2, 3]));
                } else {
                    onSecondPull();
                }
            },
            cancel(reason) {
                cancelReason = reason;
            },
        });
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => new Response(stream, { status: 200 }),
            configurable: true,
            writable: true,
        });
        const ext = new AbortController();
        const abortReason = new Error('cancelled mid-stream');
        abortReason.name = 'AbortError';
        const pending = platform.fetchBytes('fonts/truncated.woff2', 1024, 5000, ext.signal);
        await secondPull;
        ext.abort(abortReason);
        await assert.rejects(() => pending, (err) => err === abortReason);
        assert.equal(cancelReason, abortReason);
        assert.equal(stream.locked, false);
    } finally {
        if (origFetchDesc) Object.defineProperty(globalThis, 'fetch', origFetchDesc);
        else delete globalThis.fetch;
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
    }
});

test('fetchBytes preserves original read error and releases lock when reader.cancel rejects', async () => {
    const origFetchDesc = Object.getOwnPropertyDescriptor(globalThis, 'fetch');
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
        Object.defineProperty(globalThis, 'document', {
            value: { baseURI: 'https://example.test/app/' },
            configurable: true,
            writable: true,
        });
        const stream = new ReadableStream({ pull() {} });
        const realGetReader = stream.getReader.bind(stream);
        let cancelCalls = 0;
        let lockReleased = false;
        const boom = new Error('boom');
        stream.getReader = () => {
            const inner = realGetReader();
            return {
                async read() { throw boom; },
                cancel() {
                    cancelCalls += 1;
                    return Promise.reject(new Error('cancel failed'));
                },
                releaseLock() {
                    lockReleased = true;
                    inner.releaseLock();
                },
            };
        };
        Object.defineProperty(globalThis, 'fetch', {
            value: async () => ({
                ok: true,
                status: 200,
                headers: { get: () => null },
                body: stream,
                async arrayBuffer() { throw new Error('unexpected arrayBuffer'); },
            }),
            configurable: true,
            writable: true,
        });
        await assert.rejects(() => platform.fetchBytes('fonts/boom.woff2', 1024, 5000), (err) => err === boom);
        assert.equal(cancelCalls, 1);
        assert.equal(lockReleased, true);
        assert.equal(stream.locked, false);
    } finally {
        if (origFetchDesc) Object.defineProperty(globalThis, 'fetch', origFetchDesc);
        else delete globalThis.fetch;
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
    }
});

test('watchDocumentFonts notifies on external CSS font loads, ignores Rune addFontFace, and disposes cleanly', async () => {
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const origFontFaceDesc = Object.getOwnPropertyDescriptor(globalThis, 'FontFace');
    try {
        const listeners = new Map();
        const added = [];
        let resolveReady;
        const ready = new Promise((r) => { resolveReady = r; });

        class MockFontFace {
            constructor(family, source, descriptors) {
                this.family = family;
                this.source = source;
                this.descriptors = descriptors;
            }
            load() { return Promise.resolve(this); }
        }

        const mockFonts = {
            status: 'loading',
            ready,
            add(face) { added.push(face); },
            addEventListener(type, fn) {
                const set = listeners.get(type) ?? new Set();
                set.add(fn);
                listeners.set(type, set);
            },
            removeEventListener(type, fn) {
                listeners.get(type)?.delete(fn);
            },
            emit(type, event) {
                for (const fn of listeners.get(type) ?? []) fn(event);
            },
        };

        Object.defineProperty(globalThis, 'FontFace', {
            value: MockFontFace,
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'document', {
            value: { fonts: mockFonts },
            configurable: true,
            writable: true,
        });

        let changes = 0;
        const dispose = platform.watchDocumentFonts(() => { changes += 1; });

        // Rune's own addFontFace is tracked and must not cause a redraw loop.
        platform.addFontFace('Geist', new Uint8Array([0x77, 0x4f, 0x46, 0x32]), '400', 'normal');
        assert.equal(added.length, 1);
        mockFonts.emit('loadingdone', { fontfaces: [added[0]] });
        assert.equal(changes, 0);

        // External host-page CSS @font-face completion notifies Rune.
        const hostFace = new MockFontFace('SiteBrand', new Uint8Array(4), { weight: '400', style: 'normal' });
        mockFonts.emit('loadingdone', { fontfaces: [hostFace] });
        assert.equal(changes, 1);

        // Initial in-flight document.fonts.ready completion notifies once.
        resolveReady();
        await ready;
        assert.equal(changes, 2);

        // Dispose detaches the listener cleanly.
        dispose();
        mockFonts.emit('loadingdone', { fontfaces: [hostFace] });
        assert.equal(changes, 2);

        // Missing document.fonts returns a safe no-op disposer.
        Object.defineProperty(globalThis, 'document', {
            value: {},
            configurable: true,
            writable: true,
        });
        const noop = platform.watchDocumentFonts(() => { changes += 1; });
        assert.equal(typeof noop, 'function');
        noop();
        assert.equal(changes, 2);
    } finally {
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
        if (origFontFaceDesc) Object.defineProperty(globalThis, 'FontFace', origFontFaceDesc);
        else delete globalThis.FontFace;
    }
});

test('viewport propagates 200% root font-size changes on resize, ResizeObserver, and visibility return at 320px narrow width', async () => {
    const { doc, win, body, visualViewport, observers, rootStyle } = installDom({ width: 320, height: 568, rootFontSize: '16px' });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();
    assert.equal(events[0].kind, 'init');
    assert.equal(events[0].textScale, 1);

    // Browser root font-size raised to 32px (200% WCAG 1.4.4) caught on resize even if ResizeObserver lags.
    events.length = 0;
    rootStyle.fontSize = '32px';
    win.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.filter(e => e.kind === 'text_scale'), [{ kind: 'text_scale', scale: 2 }]);

    // Pinch-zoom to 2x at 320px reports scale alongside visual band without redundant documentElement
    // font-size reads on the visualViewport hot path; textScaleObserver observes the 10rem probe.
    events.length = 0;
    rootStyle.fontSize = '24px';
    visualViewport.scale = 2;
    visualViewport.dispatchEvent({ type: 'resize' });
    assert.deepEqual(events.filter(e => e.kind === 'text_scale'), []);
    assert.deepEqual(events.filter(e => e.kind === 'viewport').map(e => e.visual), [[0, 568, 568, 2]]);

    const textScaleProbe = body.children.find(el => el.style.cssText.includes('width:10rem'));
    const textScaleObs = observers.find(o => o.targets.has(textScaleProbe));
    assert.ok(textScaleObs, 'viewport must observe the 10rem text-scale probe');
    textScaleObs.trigger();
    assert.deepEqual(events.filter(e => e.kind === 'text_scale'), [{ kind: 'text_scale', scale: 1.5 }]);

    // Returning from background tab catches root font-size changes made in browser settings.
    events.length = 0;
    doc.hidden = false;
    rootStyle.fontSize = '20px';
    doc.dispatchEvent({ type: 'visibilitychange' });
    assert.deepEqual(events.filter(e => e.kind === 'text_scale'), [{ kind: 'text_scale', scale: 1.25 }]);
    assert.equal(events.some(e => e.kind === 'visibility' && e.visible === true), true);

    dispose();
});

test('viewport routes pagehide/pageshow and freeze/resume into visibility and unregisters on dispose', async () => {
    const { doc, win, body } = installDom({ width: 390, height: 844 });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();
    events.length = 0;

    // iOS Safari pagehide / Page Lifecycle freeze emit hidden even if document.hidden is still false.
    doc.hidden = false;
    doc.hasFocus = () => true;
    win.dispatchEvent({ type: 'pagehide', persisted: true });
    doc.dispatchEvent({ type: 'freeze' });
    assert.deepEqual(events, [
        { kind: 'visibility', visible: false, focused: false },
        { kind: 'visibility', visible: false, focused: false },
    ]);

    // pageshow and resume emit current visibility and refresh DPR/textScale.
    events.length = 0;
    win.dispatchEvent({ type: 'pageshow', persisted: true });
    doc.dispatchEvent({ type: 'resume' });
    assert.deepEqual(events, [
        { kind: 'visibility', visible: true, focused: true },
        { kind: 'visibility', visible: true, focused: true },
    ]);

    events.length = 0;
    dispose();
    win.dispatchEvent({ type: 'pagehide', persisted: true });
    win.dispatchEvent({ type: 'pageshow', persisted: true });
    doc.dispatchEvent({ type: 'freeze' });
    doc.dispatchEvent({ type: 'resume' });
    assert.deepEqual(events, []);
});

test('viewport caches 100lvh via ResizeObserver without reading largest.offsetHeight on visualViewport scroll', async () => {
    const { doc, win, body, visualViewport, observers } = installDom({ width: 390, height: 844 });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
    await Promise.resolve();

    const largest = body.children.find(el => el.style.cssText.includes('100lvh'));
    assert.ok(largest, 'viewport must mount a 100lvh probe');
    const largestObs = observers.find(o => o.targets.has(largest));
    assert.ok(largestObs, 'viewport must observe the 100lvh probe with ResizeObserver');

    let offsetHeightReads = 0;
    let fakeHeight = 900;
    Object.defineProperty(largest, 'offsetHeight', {
        get() { offsetHeightReads++; return fakeHeight; },
        configurable: true,
    });

    // ResizeObserver updates the cached 100lvh height from borderBoxSize with zero layout reads.
    events.length = 0;
    largestObs.cb([{ borderBoxSize: [{ blockSize: 912 }] }]);
    assert.equal(offsetHeightReads, 0);
    assert.equal(events.length, 1);
    assert.equal(events[0].kind, 'viewport');
    assert.equal(events[0].h, 912);

    // Rapid visualViewport scroll/resize events reuse the cached height without reading offsetHeight.
    events.length = 0;
    for (let i = 0; i < 5; i++) {
        visualViewport.offsetTop = i * 10;
        visualViewport.dispatchEvent({ type: 'scroll' });
    }
    assert.equal(offsetHeightReads, 0);
    assert.equal(events.length, 5);
    assert.ok(events.every(e => e.kind === 'viewport' && e.h === 912));

    // window resize refreshes 100lvh immediately so split-screen / DevTools shrink never races ResizeObserver.
    events.length = 0;
    fakeHeight = 422;
    win.dispatchEvent({ type: 'resize' });
    assert.equal(offsetHeightReads, 1);
    assert.equal(events.length, 1);
    assert.equal(events[0].kind, 'viewport');
    assert.equal(events[0].h, 422);

    // Subsequent visualViewport scroll events reuse the refreshed height with zero layout reads.
    events.length = 0;
    visualViewport.dispatchEvent({ type: 'scroll' });
    assert.equal(offsetHeightReads, 1);
    assert.equal(events[0].h, 422);

    dispose();
    assert.equal(largestObs.disconnected, true);
});

test('installPageLifecycle attaches beforeunload only while confirmLeave is true and preserves bfcache on modern windows', () => {
    const { win } = installDom();
    win.onpagehide = null;
    const handle = platform.installPageLifecycle(() => {}, () => {});

    // Clean tab: neither beforeunload nor unload is attached, preserving full bfcache eligibility.
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
    assert.equal(win.listeners.get('unload')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 1);
    assert.equal(win.listeners.get('pageshow')?.length ?? 0, 1);

    // Repeating false does not attach beforeunload.
    platform.setConfirmLeave(handle, false);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);

    // Marking dirty attaches beforeunload once; dispatching prevents default and sets returnValue = "".
    platform.setConfirmLeave(handle, true);
    platform.setConfirmLeave(handle, true);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 1);
    let prevented = false;
    const ev = {
        type: 'beforeunload',
        returnValue: undefined,
        preventDefault() { prevented = true; },
    };
    win.dispatchEvent(ev);
    assert.equal(prevented, true);
    assert.equal(ev.returnValue, '');

    // Clearing dirty detaches beforeunload immediately.
    platform.setConfirmLeave(handle, false);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
    let preventedClean = false;
    const cleanEv = {
        type: 'beforeunload',
        returnValue: undefined,
        preventDefault() { preventedClean = true; },
    };
    win.dispatchEvent(cleanEv);
    assert.equal(preventedClean, false);
    assert.equal(cleanEv.returnValue, undefined);

    // Re-arm and dispose: all listeners detach cleanly and later calls are ignored.
    platform.setConfirmLeave(handle, true);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 1);
    platform.disposePageLifecycle(handle);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pageshow')?.length ?? 0, 0);

    platform.setConfirmLeave(handle, true);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
});

test('installPageLifecycle flushes once across pagehide + unload, re-arms on bfcache pageshow, and detaches on dispose', () => {
    const { win } = installDom();
    // Omit win.onpagehide to exercise the legacy unload fallback + double-fire guard.
    let flushes = 0;
    const pageShows = [];
    const handle = platform.installPageLifecycle(() => { flushes += 1; }, persisted => pageShows.push(persisted));

    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 1);
    assert.equal(win.listeners.get('unload')?.length ?? 0, 1);
    assert.equal(win.listeners.get('pageshow')?.length ?? 0, 1);

    // pagehide flushes synchronously once; a trailing unload or second pagehide must not double-fire.
    win.dispatchEvent({ type: 'pagehide', persisted: true });
    win.dispatchEvent({ type: 'unload' });
    win.dispatchEvent({ type: 'pagehide', persisted: false });
    assert.equal(flushes, 1);

    // Non-bfcache pageshow (persisted: false) does not re-arm flush.
    win.dispatchEvent({ type: 'pageshow', persisted: false });
    win.dispatchEvent({ type: 'pagehide', persisted: false });
    assert.equal(flushes, 1);
    assert.deepEqual(pageShows, [false]);

    // bfcache restore (persisted: true) re-arms flush so the next pagehide fires again.
    win.dispatchEvent({ type: 'pageshow', persisted: true });
    assert.deepEqual(pageShows, [false, true]);
    win.dispatchEvent({ type: 'pagehide', persisted: false });
    win.dispatchEvent({ type: 'unload' });
    assert.equal(flushes, 2);

    // Teardown removes every listener and suppresses any future events.
    platform.disposePageLifecycle(handle);
    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 0);
    assert.equal(win.listeners.get('unload')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pageshow')?.length ?? 0, 0);
    win.dispatchEvent({ type: 'pageshow', persisted: true });
    win.dispatchEvent({ type: 'pagehide', persisted: false });
    win.dispatchEvent({ type: 'unload' });
    assert.equal(flushes, 2);
});

test('installPageLifecycle coordinates beforeunload across multiple mounted islands on one window', () => {
    const { win } = installDom();
    win.onpagehide = null;
    let flushesA = 0;
    let flushesB = 0;
    const a = platform.installPageLifecycle(() => { flushesA += 1; });
    const b = platform.installPageLifecycle(() => { flushesB += 1; });

    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
    platform.setConfirmLeave(a, true);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 1);
    platform.setConfirmLeave(b, true);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 1);

    // Disposing A keeps beforeunload attached because B is still dirty.
    platform.disposePageLifecycle(a);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 1);
    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 1);

    // pagehide flushes only live island B.
    win.dispatchEvent({ type: 'pagehide', persisted: false });
    assert.equal(flushesA, 0);
    assert.equal(flushesB, 1);

    // Disposing B detaches beforeunload and all shared window listeners.
    platform.disposePageLifecycle(b);
    assert.equal(win.listeners.get('beforeunload')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pagehide')?.length ?? 0, 0);
    assert.equal(win.listeners.get('pageshow')?.length ?? 0, 0);
});

function installHistoryEnv(initialHref, { pushError = null, replaceError = null, backError = null } = {}) {
    const win = new FakeEventTarget();
    const state = {
        href: initialHref,
        calls: [],
    };
    const loc = {
        get href() { return state.href; },
        get origin() { return new URL(state.href).origin; },
    };
    const hist = {
        pushState(data, title, url) {
            state.calls.push({ op: 'push', data, title, url });
            if (pushError) throw pushError;
            state.href = new URL(url, state.href).href;
        },
        replaceState(data, title, url) {
            state.calls.push({ op: 'replace', data, title, url });
            if (replaceError) throw replaceError;
            state.href = new URL(url, state.href).href;
        },
        back() {
            state.calls.push({ op: 'back' });
            if (backError) throw backError;
        },
    };
    win.location = loc;
    win.history = hist;
    const doc = { get baseURI() { return state.href; } };
    Object.defineProperty(globalThis, 'window', { value: win, configurable: true });
    Object.defineProperty(globalThis, 'location', { value: loc, configurable: true });
    Object.defineProperty(globalThis, 'history', { value: hist, configurable: true });
    Object.defineProperty(globalThis, 'document', { value: doc, configurable: true });
    return { win, state };
}

test('currentUrl reads startup deep link and watchLocation delivers Back/Forward popstate with hashchange deduplication and teardown cleanup', () => {
    const { win, state } = installHistoryEnv('https://app.example/items/42?tab=details#top');
    assert.equal(platform.currentUrl(), 'https://app.example/items/42?tab=details#top');

    const delivered = [];
    const dispose = platform.watchLocation(href => delivered.push(href));

    // Duplicate hashchange for the initial URL does not fire.
    win.dispatchEvent({ type: 'hashchange' });
    assert.deepEqual(delivered, []);

    // Back navigation fires popstate and then hashchange for the same URL: delivered once.
    state.href = 'https://app.example/items/42?tab=details#summary';
    win.dispatchEvent({ type: 'popstate' });
    win.dispatchEvent({ type: 'hashchange' });
    assert.deepEqual(delivered, ['https://app.example/items/42?tab=details#summary']);

    // Hash-only navigation firing hashchange alone still delivers.
    state.href = 'https://app.example/items/42?tab=details#comments';
    win.dispatchEvent({ type: 'hashchange' });
    assert.deepEqual(delivered, [
        'https://app.example/items/42?tab=details#summary',
        'https://app.example/items/42?tab=details#comments',
    ]);

    // Programmatic pushUrl / replaceUrl update history without firing watchLocation,
    // and pressing Back afterward still delivers the previous URL.
    const pushed = platform.pushUrl('/settings');
    assert.equal(pushed, 'https://app.example/settings');
    assert.equal(platform.currentUrl(), 'https://app.example/settings');
    assert.equal(delivered.length, 2);

    const replaced = platform.replaceUrl('?section=audio#vol');
    assert.equal(replaced, 'https://app.example/settings?section=audio#vol');
    assert.equal(platform.currentUrl(), 'https://app.example/settings?section=audio#vol');
    assert.equal(delivered.length, 2);
    assert.deepEqual(
        state.calls.map(c => [c.op, c.url]),
        [
            ['push', 'https://app.example/settings'],
            ['replace', 'https://app.example/settings?section=audio#vol'],
        ],
    );

    // Back to previous URL after pushUrl/replaceUrl delivers once.
    state.href = 'https://app.example/items/42?tab=details#comments';
    win.dispatchEvent({ type: 'popstate' });
    win.dispatchEvent({ type: 'hashchange' });
    assert.equal(delivered.length, 3);
    assert.equal(delivered[2], 'https://app.example/items/42?tab=details#comments');

    // syncLocation keeps watcher in step when external/same_tab_router code calls history.pushState directly.
    state.href = 'https://app.example/external';
    assert.equal(platform.syncLocation(), 'https://app.example/external');
    state.href = 'https://app.example/items/42?tab=details#comments';
    win.dispatchEvent({ type: 'popstate' });
    assert.equal(delivered.length, 4);

    // Teardown removes both popstate and hashchange listeners and is idempotent.
    dispose();
    dispose();
    assert.equal(win.listeners.get('popstate')?.length ?? 0, 0);
    assert.equal(win.listeners.get('hashchange')?.length ?? 0, 0);
    state.href = 'https://app.example/after-dispose';
    win.dispatchEvent({ type: 'popstate' });
    win.dispatchEvent({ type: 'hashchange' });
    assert.equal(delivered.length, 4);
});

test('pushUrl and replaceUrl reject cross-origin or non-HTTP URLs and catch browser SecurityError cleanly', () => {
    const { state } = installHistoryEnv('https://app.example/home');

    assert.throws(() => platform.pushUrl('https://evil.example/phish'), /origin/i);
    assert.throws(() => platform.replaceUrl('http://app.example/downgrade'), /origin/i);
    assert.throws(() => platform.pushUrl('javascript:alert(1)'), /scheme/i);
    assert.throws(() => platform.replaceUrl('mailto:user@example.com'), /scheme/i);
    assert.equal(state.calls.length, 0);
    assert.equal(platform.currentUrl(), 'https://app.example/home');

    // Browser SecurityError from history.pushState / replaceState is caught cleanly without updating watcher state.
    const secErr = new DOMException('Blocked by sandboxed origin', 'SecurityError');
    const sec = installHistoryEnv('https://app.example/home', { pushError: secErr, replaceError: secErr });
    const seen = [];
    const dispose = platform.watchLocation(href => seen.push(href));
    assert.throws(() => platform.pushUrl('/blocked'), /sandboxed origin/);
    assert.throws(() => platform.replaceUrl('/blocked'), /sandboxed origin/);
    assert.equal(platform.currentUrl(), 'https://app.example/home');
    sec.state.href = 'https://app.example/back';
    sec.win.dispatchEvent({ type: 'popstate' });
    assert.deepEqual(seen, ['https://app.example/back']);
    dispose();
});

test('watchLocation forwards same-URL popstate while deduplicating hashchange, and historyBack invokes history.back cleanly', () => {
    const { win, state } = installHistoryEnv('https://app.example/items/42');
    const events = [];
    const dispose = platform.watchLocation((href, isPopstate) => events.push([href, isPopstate]));

    // Same-URL pushUrl (modal Back-guard) does not fire callback and leaves history.state null.
    assert.equal(platform.pushUrl('/items/42'), 'https://app.example/items/42');
    assert.equal(state.calls[0].data, null);
    assert.deepEqual(events, []);

    // Same-URL popstate fires with isPopstate=true; trailing hashchange for the same URL is skipped.
    win.dispatchEvent({ type: 'popstate' });
    win.dispatchEvent({ type: 'hashchange' });
    win.dispatchEvent({ type: 'popstate' });
    assert.deepEqual(events, [
        ['https://app.example/items/42', true],
        ['https://app.example/items/42', true],
    ]);

    // Hashchange to a new fragment delivers with isPopstate=false; duplicate hashchange is skipped.
    state.href = 'https://app.example/items/42#details';
    win.dispatchEvent({ type: 'hashchange' });
    win.dispatchEvent({ type: 'hashchange' });
    assert.deepEqual(events[2], ['https://app.example/items/42#details', false]);
    assert.equal(events.length, 3);

    // Empty href is ignored on popstate.
    state.href = '';
    win.dispatchEvent({ type: 'popstate' });
    assert.equal(events.length, 3);
    dispose();

    // historyBack calls history.back(), swallows errors, and no-ops when unavailable.
    platform.historyBack();
    assert.deepEqual(state.calls.at(-1), { op: 'back' });

    const errEnv = installHistoryEnv('https://app.example/home', { backError: new Error('blocked') });
    assert.doesNotThrow(() => platform.historyBack());
    assert.deepEqual(errEnv.state.calls, [{ op: 'back' }]);

    errEnv.win.history = null;
    Object.defineProperty(globalThis, 'history', { value: null, configurable: true });
    assert.doesNotThrow(() => platform.historyBack());
});

test('pngBytes downscales >4 MP images, retries once at 0.5x on oversize PNG, and zeroes canvas backing store in finally', async () => {
    const origCreateBitmap = globalThis.createImageBitmap;
    const origOffscreen = globalThis.OffscreenCanvas;
    try {
        const canvases = [];
        const drawCalls = [];
        let closedCount = 0;
        let nextDim = [4032, 3024];
        let mode = 'fit';
        const smallPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 4, 3, 2, 1]);
        const bigPng = new Uint8Array(2048);

        Object.defineProperty(globalThis, 'createImageBitmap', {
            value: async () => ({ width: nextDim[0], height: nextDim[1], close() { closedCount++; } }),
            configurable: true,
        });
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class TrackingOffscreenCanvas {
                constructor(w, h) {
                    this.width = w;
                    this.height = h;
                    this.initial = [w, h];
                    this.encodeSizes = [];
                    canvases.push(this);
                }
                getContext() {
                    return {
                        drawImage: (_bmp, x, y, dw, dh) => drawCalls.push([x, y, dw, dh]),
                    };
                }
                async convertToBlob() {
                    this.encodeSizes.push([this.width, this.height]);
                    if (mode === 'throw') throw new Error('boom');
                    if (mode === 'retry' && this.encodeSizes.length === 1) {
                        return new Blob([bigPng], { type: 'image/png' });
                    }
                    if (mode === 'alwaysBig') {
                        return new Blob([bigPng], { type: 'image/png' });
                    }
                    return new Blob([smallPng], { type: 'image/png' });
                }
            },
            configurable: true,
        });

        const jpegBlob = new Blob([new Uint8Array([0xff, 0xd8, 0xff])], { type: 'image/jpeg' });

        // 1. 12 MP photo downscales proportionally to <= 4_000_000 px and zeroes canvas in finally.
        mode = 'fit';
        const out1 = await platform.pngBytes(jpegBlob, 1024);
        assert.deepEqual(out1, smallPng);
        const c1 = canvases.at(-1);
        assert.deepEqual(c1.initial, [2309, 1732]);
        assert.ok(c1.initial[0] * c1.initial[1] <= 4_000_000);
        assert.deepEqual(drawCalls.at(-1), [0, 0, 2309, 1732]);
        assert.equal(c1.width, 0);
        assert.equal(c1.height, 0);
        assert.equal(closedCount, 1);

        // 2. Oversize PNG on first attempt retries once at 0.5x scale (1154x866) and succeeds.
        mode = 'retry';
        const out2 = await platform.pngBytes(jpegBlob, 1024);
        assert.deepEqual(out2, smallPng);
        const c2 = canvases.at(-1);
        assert.deepEqual(c2.encodeSizes, [[2309, 1732], [1154, 866]]);
        assert.deepEqual(drawCalls.at(-1), [0, 0, 1154, 866]);
        assert.equal(c2.width, 0);
        assert.equal(c2.height, 0);
        assert.equal(closedCount, 2);

        // 3. Oversize PNG on both attempts returns undefined after exactly one 0.5x retry.
        mode = 'alwaysBig';
        const out3 = await platform.pngBytes(jpegBlob, 1024);
        assert.equal(out3, undefined);
        const c3 = canvases.at(-1);
        assert.deepEqual(c3.encodeSizes, [[2309, 1732], [1154, 866]]);
        assert.equal(c3.width, 0);
        assert.equal(c3.height, 0);
        assert.equal(closedCount, 3);

        // 4. Error inside convertToBlob still zeroes canvas and closes bitmap in finally.
        mode = 'throw';
        const out4 = await platform.pngBytes(jpegBlob, 1024);
        assert.equal(out4, undefined);
        const c4 = canvases.at(-1);
        assert.equal(c4.width, 0);
        assert.equal(c4.height, 0);
        assert.equal(closedCount, 4);

        // 5. Fallback getImageData + encodePngAsync path retries at 0.5x when first attempt is too_large
        // and zeroes canvas in finally.
        nextDim = [16, 16];
        const fallbackCanvases = [];
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class FallbackOffscreenCanvas {
                constructor(w, h) {
                    this.width = w;
                    this.height = h;
                    this.reads = [];
                    fallbackCanvases.push(this);
                }
                getContext() {
                    return {
                        drawImage() {},
                        getImageData: (_x, _y, w, h) => {
                            this.reads.push([w, h]);
                            // Incompressible pseudo-random RGBA: 16x16 (~1 KiB) exceeds max, 8x8 (~320 B) fits.
                            const data = new Uint8Array(w * h * 4);
                            let x = 0x9e3779b9;
                            for (let i = 0; i < data.length; i++) {
                                x ^= x << 13;
                                x ^= x >>> 17;
                                x ^= x << 5;
                                data[i] = x & 0xff;
                            }
                            return { data };
                        },
                    };
                }
            },
            configurable: true,
        });
        // Pick a budget between an 8x8 noisy PNG (~250 B) and a 16x16 noisy PNG (~850 B).
        const outFallback = await platform.pngBytes(jpegBlob, 450);
        assert.ok(outFallback instanceof Uint8Array);
        const dec = await decodeTestPng(outFallback);
        assert.equal(dec.width, 8);
        assert.equal(dec.height, 8);
        const cf = fallbackCanvases.at(-1);
        assert.deepEqual(cf.reads, [[16, 16], [8, 8]]);
        assert.equal(cf.width, 0);
        assert.equal(cf.height, 0);
        assert.equal(closedCount, 5);
    } finally {
        Object.defineProperty(globalThis, 'createImageBitmap', { value: origCreateBitmap, configurable: true });
        Object.defineProperty(globalThis, 'OffscreenCanvas', { value: origOffscreen, configurable: true });
    }
});

test('viewport emits clock_change on visibilitychange resume after timezone change or coarse wall-clock drift', async () => {
    const { doc, win } = installDom({ width: 800, height: 600 });
    let fakeWallMs = 1_768_435_200_000;
    let fakeMonoMs = 1_000;
    let fakeTzOffset = 0;

    const origDateNow = Date.now;
    const origGetTzOffset = Date.prototype.getTimezoneOffset;
    const origPerfNow = performance.now.bind(performance);
    Date.now = () => fakeWallMs;
    Date.prototype.getTimezoneOffset = () => fakeTzOffset;
    performance.now = () => fakeMonoMs;

    try {
        const events = [];
        const dispose = platform.viewport(doc.createElement('canvas'), (raw) => events.push(JSON.parse(raw)), false);
        await Promise.resolve();
        events.length = 0;

        // Hide tab at t=0.
        doc.hidden = true;
        doc.dispatchEvent({ type: 'visibilitychange' });
        events.length = 0;

        // Small sub-threshold jitter (100 ms) must not emit clock_change.
        fakeWallMs += 500;
        fakeMonoMs += 400;
        doc.hidden = false;
        doc.dispatchEvent({ type: 'visibilitychange' });
        assert.equal(events.some((e) => e.kind === 'clock_change'), false);

        // Background sleep: wall clock advances 120 s while monotonic performance.now() barely moves.
        doc.hidden = true;
        doc.dispatchEvent({ type: 'visibilitychange' });
        events.length = 0;
        fakeWallMs += 120_000;
        fakeMonoMs += 50;
        doc.hidden = false;
        doc.dispatchEvent({ type: 'visibilitychange' });
        assert.deepEqual(
            events.filter((e) => e.kind === 'clock_change'),
            [{ kind: 'clock_change', change: 'significant_time' }],
        );

        // Backward wall-clock jump reports system_clock.
        doc.hidden = true;
        doc.dispatchEvent({ type: 'visibilitychange' });
        events.length = 0;
        fakeWallMs -= 10_000;
        fakeMonoMs += 100;
        doc.hidden = false;
        doc.dispatchEvent({ type: 'visibilitychange' });
        assert.deepEqual(
            events.filter((e) => e.kind === 'clock_change'),
            [{ kind: 'clock_change', change: 'system_clock' }],
        );

        // Time zone offset shift reports time_zone.
        doc.hidden = true;
        doc.dispatchEvent({ type: 'visibilitychange' });
        events.length = 0;
        fakeTzOffset = -600;
        doc.hidden = false;
        doc.dispatchEvent({ type: 'visibilitychange' });
        assert.deepEqual(
            events.filter((e) => e.kind === 'clock_change'),
            [{ kind: 'clock_change', change: 'time_zone' }],
        );

        dispose();
    } finally {
        Date.now = origDateNow;
        Date.prototype.getTimezoneOffset = origGetTzOffset;
        performance.now = origPerfNow;
    }
});

test('writeStaticSnapshot, readStaticSnapshot, and clearStaticSnapshot round-trip via localStorage and handle errors', () => {
    const saved = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    const store = new Map();
    const fakeStorage = {
        getItem(k) { return store.has(k) ? store.get(k) : null; },
        setItem(k, v) { store.set(k, String(v)); },
        removeItem(k) { store.delete(k); },
    };
    try {
        Object.defineProperty(globalThis, 'localStorage', { value: fakeStorage, configurable: true, writable: true });
        assert.equal(platform.readStaticSnapshot('rune:snap'), undefined);
        platform.writeStaticSnapshot('rune:snap', '<style data-rune-static></style><main data-rune-static></main>');
        assert.equal(
            platform.readStaticSnapshot('rune:snap'),
            '<style data-rune-static></style><main data-rune-static></main>',
        );
        platform.clearStaticSnapshot('rune:snap');
        assert.equal(platform.readStaticSnapshot('rune:snap'), undefined);

        // Unavailable storage throws on write and degrades cleanly on read/clear.
        Object.defineProperty(globalThis, 'localStorage', { value: undefined, configurable: true, writable: true });
        assert.throws(() => platform.writeStaticSnapshot('rune:snap', 'x'), /unavailable/i);
        assert.equal(platform.readStaticSnapshot('rune:snap'), undefined);
        platform.clearStaticSnapshot('rune:snap');

        // QuotaExceededError propagates from writeStaticSnapshot so Rust returns Err.
        Object.defineProperty(globalThis, 'localStorage', {
            value: {
                getItem() { throw new Error('blocked'); },
                setItem() { throw new DOMException('Quota exceeded', 'QuotaExceededError'); },
                removeItem() { throw new Error('blocked'); },
            },
            configurable: true,
            writable: true,
        });
        assert.throws(() => platform.writeStaticSnapshot('rune:snap', 'x'), /Quota/i);
        assert.equal(platform.readStaticSnapshot('rune:snap'), undefined);
        platform.clearStaticSnapshot('rune:snap');
    } finally {
        if (saved) Object.defineProperty(globalThis, 'localStorage', saved);
        else delete globalThis.localStorage;
    }
});
test('viewport coalesces visualViewport resize and scroll bursts into one rAF pass without redundant style reads and cancels on dispose', async () => {
    const { doc, win, body, documentElement, visualViewport, observers, rootStyle } = installDom({
        width: 390,
        height: 844,
        rootFontSize: '16px',
    });
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    let nextRafId = 1;
    const rafQueue = new Map();
    const cancelledRafIds = [];
    const flushRaf = () => {
        const entries = [...rafQueue.entries()];
        rafQueue.clear();
        for (const [, cb] of entries) cb(16);
    };
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        value: (cb) => {
            const id = nextRafId++;
            rafQueue.set(id, cb);
            return id;
        },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        value: (id) => {
            cancelledRafIds.push(id);
            rafQueue.delete(id);
        },
        configurable: true,
    });

    const insetStyle = { paddingTop: '47', paddingRight: '0', paddingBottom: '34', paddingLeft: '0' };
    let rootFontReads = 0;
    let probeStyleReads = 0;
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: (el) => {
            if (el === documentElement) {
                rootFontReads++;
                return rootStyle;
            }
            probeStyleReads++;
            return insetStyle;
        },
        configurable: true,
    });

    try {
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const events = [];
        const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
        await Promise.resolve();
        assert.equal(events.length, 1);
        assert.equal(events[0].kind, 'init');
        assert.deepEqual(events[0].insets, [47, 0, 34, 0]);

        // Reset counters after startup snapshot: a burst of visualViewport resize + scroll events
        // within one frame coalesces into a single rAF with zero getComputedStyle calls.
        events.length = 0;
        rootFontReads = 0;
        probeStyleReads = 0;
        visualViewport.height = 500;
        visualViewport.dispatchEvent({ type: 'resize' });
        visualViewport.offsetTop = 10;
        visualViewport.dispatchEvent({ type: 'scroll' });
        visualViewport.height = 389;
        visualViewport.dispatchEvent({ type: 'resize' });
        visualViewport.offsetTop = 24;
        visualViewport.height = 362;
        visualViewport.dispatchEvent({ type: 'scroll' });

        assert.equal(events.length, 0, 'visualViewport burst must wait for the coalesced rAF');
        assert.equal(rafQueue.size, 1, 'multiple resize+scroll events share one pending rAF');
        assert.equal(rootFontReads, 0);
        assert.equal(probeStyleReads, 0);

        flushRaf();
        assert.equal(events.length, 1, 'coalesced rAF emits one viewport snapshot');
        assert.equal(events[0].kind, 'viewport');
        assert.deepEqual(events[0].visual, [24, 386, 844]);
        assert.deepEqual(events[0].insets, [47, 0, 34, 0]);
        assert.equal(rootFontReads, 0, 'visualViewport hot path must not re-read documentElement.fontSize');
        assert.equal(probeStyleReads, 0, 'visualViewport hot path must reuse cached safe-area insets');

        // Visual-only closing burst restores the full [0, 844, 844] band in one rAF with zero style reads.
        events.length = 0;
        visualViewport.offsetTop = 12;
        visualViewport.height = 620;
        visualViewport.dispatchEvent({ type: 'resize' });
        visualViewport.dispatchEvent({ type: 'scroll' });
        visualViewport.offsetTop = 0;
        visualViewport.height = 844;
        visualViewport.dispatchEvent({ type: 'resize' });
        visualViewport.dispatchEvent({ type: 'scroll' });
        assert.equal(rafQueue.size, 1);
        flushRaf();
        assert.equal(events.length, 1);
        assert.deepEqual(events[0].visual, [0, 844, 844]);
        assert.equal(rootFontReads, 0);
        assert.equal(probeStyleReads, 0);

        // Safe-area ResizeObserver refreshes probe insets on demand.
        const probe = body.children.find(el => el.style.cssText.includes('safe-area-inset-top'));
        const insetsObs = observers.find(o => o.targets.has(probe));
        assert.ok(insetsObs, 'viewport must observe the safe-area probe');
        events.length = 0;
        insetStyle.paddingBottom = '0';
        insetsObs.trigger();
        assert.equal(probeStyleReads, 1);
        assert.equal(rootFontReads, 0);
        assert.equal(events.length, 1);
        assert.deepEqual(events[0].insets, [47, 0, 0, 0]);

        // window.resize cancels any queued visualViewport rAF and flushes immediately with fresh
        // insets and root font-size check (no duplicate event when rAF runs).
        events.length = 0;
        visualViewport.offsetTop = 0;
        visualViewport.height = 844;
        visualViewport.dispatchEvent({ type: 'scroll' });
        assert.equal(rafQueue.size, 1);
        const cancelledBeforeResize = cancelledRafIds.length;
        insetStyle.paddingTop = '20';
        win.dispatchEvent({ type: 'resize' });
        assert.equal(rafQueue.size, 0, 'window.resize cancels pending visualViewport rAF');
        assert.equal(cancelledRafIds.length, cancelledBeforeResize + 1);
        assert.equal(events.length, 1);
        assert.deepEqual(events[0].insets, [20, 0, 0, 0]);
        flushRaf();
        assert.equal(events.length, 1);

        // dispose() cancels any pending visualViewport rAF and suppresses further callbacks.
        events.length = 0;
        visualViewport.height = 400;
        visualViewport.dispatchEvent({ type: 'resize' });
        assert.equal(rafQueue.size, 1);
        const cancelledBeforeDispose = cancelledRafIds.length;
        dispose();
        assert.equal(rafQueue.size, 0, 'dispose cancels pending visualViewport rAF');
        assert.equal(cancelledRafIds.length, cancelledBeforeDispose + 1);
        flushRaf();
        assert.equal(events.length, 0);
    } finally {
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
    }
});

test('viewport invalidates cached safe-area insets on rotation or width change before ResizeObserver fires', async () => {
    const { doc, body, visualViewport, documentElement, rootStyle } = installDom({
        width: 390,
        height: 844,
        rootFontSize: '16px',
    });
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origScreen = Object.getOwnPropertyDescriptor(globalThis, 'screen');
    let nextRafId = 1;
    const rafQueue = new Map();
    const flushRaf = () => {
        const entries = [...rafQueue.entries()];
        rafQueue.clear();
        for (const [, cb] of entries) cb(16);
    };
    const orientation = Object.assign(new FakeEventTarget(), { type: 'portrait-primary', angle: 0 });
    Object.defineProperty(globalThis, 'screen', { value: { orientation }, configurable: true });
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        value: (cb) => {
            const id = nextRafId++;
            rafQueue.set(id, cb);
            return id;
        },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        value: (id) => { rafQueue.delete(id); },
        configurable: true,
    });

    const insetStyle = { paddingTop: '47', paddingRight: '0', paddingBottom: '34', paddingLeft: '0' };
    let probeStyleReads = 0;
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: (el) => {
            if (el === documentElement) return rootStyle;
            probeStyleReads++;
            return insetStyle;
        },
        configurable: true,
    });

    try {
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const events = [];
        const dispose = platform.viewport(canvas, msg => events.push(JSON.parse(msg)), false);
        await Promise.resolve();
        assert.deepEqual(events[0].insets, [47, 0, 34, 0]);

        // Ordinary portrait keyboard resize (same innerWidth 390) reuses cached insets (0 reads).
        events.length = 0;
        probeStyleReads = 0;
        visualViewport.height = 500;
        visualViewport.dispatchEvent({ type: 'resize' });
        flushRaf();
        assert.equal(probeStyleReads, 0);
        assert.deepEqual(events[0].insets, [47, 0, 34, 0]);

        // Portrait -> landscape rotation where visualViewport fires BEFORE ResizeObserver and
        // window.resize: width change invalidates cached insets on the very first landscape frame.
        events.length = 0;
        Object.defineProperty(globalThis, 'innerWidth', { value: 844, configurable: true });
        Object.defineProperty(globalThis, 'innerHeight', { value: 390, configurable: true });
        orientation.type = 'landscape-primary';
        orientation.angle = 90;
        insetStyle.paddingTop = '0';
        insetStyle.paddingRight = '47';
        insetStyle.paddingBottom = '21';
        insetStyle.paddingLeft = '47';
        visualViewport.height = 390;
        visualViewport.dispatchEvent({ type: 'resize' });
        flushRaf();
        assert.equal(probeStyleReads, 1, 'first landscape frame refreshes insets before ResizeObserver');
        assert.deepEqual(events[0].insets, [0, 47, 21, 47]);

        // Subsequent landscape keyboard animations keep 0 style reads while width stays 844.
        events.length = 0;
        visualViewport.height = 200;
        visualViewport.dispatchEvent({ type: 'resize' });
        flushRaf();
        assert.equal(probeStyleReads, 1);
        assert.deepEqual(events[0].insets, [0, 47, 21, 47]);

        // 180-degree landscape flip (same width 844, notch moves side): screen.orientation change
        // invalidates cached insets immediately even when ResizeObserver has not fired yet.
        events.length = 0;
        orientation.type = 'landscape-secondary';
        orientation.angle = 270;
        insetStyle.paddingLeft = '0';
        insetStyle.paddingRight = '47';
        orientation.dispatchEvent({ type: 'change' });
        assert.equal(probeStyleReads, 2);
        assert.equal(events.length, 1);
        assert.deepEqual(events[0].insets, [0, 47, 21, 0]);

        dispose();
        assert.equal(orientation.listeners.get('change')?.length ?? 0, 0, 'dispose detaches orientation listener');
    } finally {
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
        if (origScreen) Object.defineProperty(globalThis, 'screen', origScreen);
        else delete globalThis.screen;
    }
});

test('disposeAllViewports detaches active viewport listeners idempotently', () => {
    const { doc, win } = installDom({ width: 800, height: 600 });
    const events = [];
    const dispose = platform.viewport(
        doc.createElement('canvas'),
        (raw) => events.push(JSON.parse(raw)),
        false,
    );
    platform.disposeAllViewports();
    // Second call and calling the returned disposer must be safe no-ops.
    platform.disposeAllViewports();
    dispose();
    win.dispatchEvent({ type: 'focus' });
    doc.dispatchEvent({ type: 'visibilitychange' });
    assert.equal(events.length, 0);
});

test('viewport focus retries dropped reentrant callbacks once in a microtask with live document.hasFocus()', async () => {
    const { doc, win } = installDom({ width: 800, height: 600 });
    let focused = false;
    doc.hasFocus = () => focused;
    let busy = false;
    let returnVal = undefined;
    const seen = [];
    const delivered = [];
    const dispose = platform.viewport(
        doc.createElement('canvas'),
        (raw) => {
            const ev = JSON.parse(raw);
            if (ev.kind !== 'focus') return true;
            seen.push(ev.focused);
            if (busy) return false;
            delivered.push(ev.focused);
            return returnVal;
        },
        false,
    );
    await Promise.resolve();
    try {
        // (e) Returning undefined or true stays synchronous with no extra microtask.
        focused = true;
        returnVal = undefined;
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(delivered, [true]);
        returnVal = true;
        focused = false;
        win.dispatchEvent({ type: 'blur' });
        assert.deepEqual(delivered, [true, false]);
        await Promise.resolve();
        assert.deepEqual(delivered, [true, false]);
        assert.deepEqual(seen, [true, false]);

        // (a) Reentrant focus (callback returns false) replays once in a microtask with live hasFocus().
        seen.length = 0;
        delivered.length = 0;
        busy = true;
        focused = true;
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(seen, [true]);
        assert.deepEqual(delivered, []);
        busy = false;
        await Promise.resolve();
        assert.deepEqual(delivered, [true]);
        await Promise.resolve();
        assert.deepEqual(delivered, [true]);

        // Bounded to a single retry even if callback stays busy in the microtask.
        seen.length = 0;
        busy = true;
        win.dispatchEvent({ type: 'focus' });
        await Promise.resolve();
        await Promise.resolve();
        assert.deepEqual(seen, [true, true]);

        // (b) Multiple reentrant focus/blur events in the same turn coalesce to final hasFocus().
        seen.length = 0;
        delivered.length = 0;
        focused = true;
        win.dispatchEvent({ type: 'focus' });
        focused = false;
        win.dispatchEvent({ type: 'blur' });
        focused = true;
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(delivered, []);
        focused = false;
        busy = false;
        await Promise.resolve();
        assert.deepEqual(delivered, [false]);
        await Promise.resolve();
        assert.deepEqual(delivered, [false]);

        // (c) A synchronous delivery before the microtask cancels the redundant replay.
        seen.length = 0;
        delivered.length = 0;
        busy = true;
        focused = true;
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(delivered, []);
        busy = false;
        focused = false;
        win.dispatchEvent({ type: 'blur' });
        assert.deepEqual(delivered, [false]);
        await Promise.resolve();
        assert.deepEqual(delivered, [false]);

        // (d) dispose() before the microtask drops the queued retry, and later events are ignored.
        seen.length = 0;
        delivered.length = 0;
        busy = true;
        focused = true;
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(seen, [true]);
        busy = false;
        dispose();
        await Promise.resolve();
        assert.deepEqual(delivered, []);
        win.dispatchEvent({ type: 'focus' });
        assert.deepEqual(delivered, []);
    } finally {
        dispose();
    }
});

test('disposeAllClipboardWrites cancels deferred writeClipboardImage timers before extract runs', async () => {
    const origNav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const origClipItem = Object.getOwnPropertyDescriptor(globalThis, 'ClipboardItem');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const pendingTimers = new Map();
    let nextTimerId = 1;
    let cleared = 0;
    let extractCalls = 0;
    let checkCalls = 0;

    globalThis.setTimeout = (fn) => {
        const id = nextTimerId++;
        pendingTimers.set(id, fn);
        return id;
    };
    globalThis.clearTimeout = (id) => {
        if (pendingTimers.delete(id)) cleared += 1;
    };
    Object.defineProperty(globalThis, 'ClipboardItem', {
        value: class FakeClipboardItem { constructor(items) { this.items = items; } },
        configurable: true,
        writable: true,
    });
    Object.defineProperty(globalThis, 'navigator', {
        value: {
            clipboard: {
                write() { return new Promise(() => {}); },
            },
        },
        configurable: true,
        writable: true,
    });

    try {
        void platform.writeClipboardImage(
            () => { extractCalls += 1; return { png: new Uint8Array([1, 2, 3]) }; },
            () => { checkCalls += 1; return true; },
            1024,
        );
        assert.equal(pendingTimers.size, 1);

        platform.disposeAllClipboardWrites();
        assert.equal(cleared, 1, 'deferred clipboard encode timer must be cancelled');
        assert.equal(pendingTimers.size, 0);
        // Repeated disposal is idempotent.
        platform.disposeAllClipboardWrites();
        assert.equal(extractCalls, 0);
        assert.equal(checkCalls, 0);
    } finally {
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origNav) Object.defineProperty(globalThis, 'navigator', origNav);
        else delete globalThis.navigator;
        if (origClipItem) Object.defineProperty(globalThis, 'ClipboardItem', origClipItem);
        else delete globalThis.ClipboardItem;
    }
});

test('visualViewportScale reads live finite positive scale and defaults to 1', () => {
    const { win } = installDom({ width: 800, height: 600 });
    win.visualViewport = { scale: 2.25 };
    assert.equal(platform.visualViewportScale(), 2.25);

    win.visualViewport = { scale: 0 };
    assert.equal(platform.visualViewportScale(), 1);

    win.visualViewport = { scale: -1.5 };
    assert.equal(platform.visualViewportScale(), 1);

    win.visualViewport = { scale: Number.NaN };
    assert.equal(platform.visualViewportScale(), 1);

    win.visualViewport = null;
    assert.equal(platform.visualViewportScale(), 1);
});

test('scheduleIdleTask pairs requestIdleCallback(timeout: 200) with a 250 ms backstop and cancels its twin', () => {
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origCancelRic = Object.getOwnPropertyDescriptor(globalThis, 'cancelIdleCallback');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const idleCallbacks = new Map();
    const timers = new Map();
    let nextIdleId = 1;
    let nextTimerId = 1;
    let clearedIdle = 0;
    let clearedTimers = 0;
    let seenIdleTimeout = null;
    let seenTimerDelay = null;

    globalThis.requestIdleCallback = (fn, opts) => {
        seenIdleTimeout = opts?.timeout ?? null;
        const id = nextIdleId++;
        idleCallbacks.set(id, fn);
        return id;
    };
    globalThis.cancelIdleCallback = (id) => {
        if (idleCallbacks.delete(id)) clearedIdle += 1;
    };
    globalThis.setTimeout = (fn, delay) => {
        seenTimerDelay = delay;
        const id = nextTimerId++;
        timers.set(id, fn);
        return id;
    };
    globalThis.clearTimeout = (id) => {
        if (timers.delete(id)) clearedTimers += 1;
    };

    try {
        // Case 1: requestIdleCallback fires first -> cancels backstop timer and runs cb once.
        let calls = 0;
        const cancel1 = platform.scheduleIdleTask(() => { calls += 1; }, 200, 50);
        assert.equal(seenIdleTimeout, 200);
        assert.equal(seenTimerDelay, 250);
        assert.equal(idleCallbacks.size, 1);
        assert.equal(timers.size, 1);

        const [[idleId1, idleFn]] = idleCallbacks.entries();
        const [[, backstopFn]] = timers.entries();
        idleCallbacks.delete(idleId1);
        idleFn();
        assert.equal(calls, 1);
        assert.equal(clearedTimers, 1, 'requestIdleCallback firing must cancel its setTimeout backstop');
        assert.equal(clearedIdle, 0, 'requestIdleCallback firing does not call cancelIdleCallback on itself');
        assert.equal(timers.size, 0);
        // Even if the twin fired anyway or cancel() is called after, cb never runs twice.
        backstopFn();
        cancel1();
        assert.equal(calls, 1);

        // Case 2: backstop setTimeout fires first -> cancels requestIdleCallback and runs cb once.
        let calls2 = 0;
        platform.scheduleIdleTask(() => { calls2 += 1; }, 200, 50);
        const [[, idleFn2]] = idleCallbacks.entries();
        const [[timerId2, backstopFn2]] = timers.entries();
        timers.delete(timerId2);
        backstopFn2();
        assert.equal(calls2, 1);
        assert.equal(clearedIdle, 1, 'setTimeout backstop firing must cancel its requestIdleCallback twin');
        assert.equal(clearedTimers, 1, 'setTimeout backstop firing does not call clearTimeout on itself');
        assert.equal(idleCallbacks.size, 0);
        idleFn2();
        assert.equal(calls2, 1);
    } finally {
        platform.disposeAllIdleTasks();
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
        else delete globalThis.requestIdleCallback;
        if (origCancelRic) Object.defineProperty(globalThis, 'cancelIdleCallback', origCancelRic);
        else delete globalThis.cancelIdleCallback;
    }
});

test('scheduleIdleTask falls back to setTimeout(fallbackMs) when requestIdleCallback is absent (Safari)', () => {
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const timers = new Map();
    let nextTimerId = 1;
    let seenDelay = null;

    delete globalThis.requestIdleCallback;
    globalThis.setTimeout = (fn, delay) => {
        seenDelay = delay;
        const id = nextTimerId++;
        timers.set(id, fn);
        return id;
    };
    globalThis.clearTimeout = (id) => {
        timers.delete(id);
    };

    try {
        let calls = 0;
        const cancel = platform.scheduleIdleTask(() => { calls += 1; }, 200, 50);
        assert.equal(seenDelay, 50);
        assert.equal(timers.size, 1);

        const [fn] = timers.values();
        fn();
        assert.equal(calls, 1);
        cancel();
        fn();
        assert.equal(calls, 1);
    } finally {
        platform.disposeAllIdleTasks();
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
    }
});

test('scheduleIdleTask cancel and disposeAllIdleTasks are idempotent and prevent invocation', () => {
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origCancelRic = Object.getOwnPropertyDescriptor(globalThis, 'cancelIdleCallback');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const idleCallbacks = new Map();
    const timers = new Map();
    let nextIdleId = 1;
    let nextTimerId = 1;
    let clearedIdle = 0;
    let clearedTimers = 0;

    globalThis.requestIdleCallback = (fn) => {
        const id = nextIdleId++;
        idleCallbacks.set(id, fn);
        return id;
    };
    globalThis.cancelIdleCallback = (id) => {
        if (idleCallbacks.delete(id)) clearedIdle += 1;
    };
    globalThis.setTimeout = (fn) => {
        const id = nextTimerId++;
        timers.set(id, fn);
        return id;
    };
    globalThis.clearTimeout = (id) => {
        if (timers.delete(id)) clearedTimers += 1;
    };

    try {
        let calls = 0;
        const cancelA = platform.scheduleIdleTask(() => { calls += 1; }, 200, 50);
        const cancelB = platform.scheduleIdleTask(() => { calls += 1; }, 200, 50);
        assert.equal(idleCallbacks.size, 2);
        assert.equal(timers.size, 2);

        // Explicit cancel on task A is idempotent.
        cancelA();
        cancelA();
        assert.equal(clearedIdle, 1);
        assert.equal(clearedTimers, 1);
        assert.equal(idleCallbacks.size, 1);
        assert.equal(timers.size, 1);

        // disposeAllIdleTasks cancels remaining task B and is idempotent.
        platform.disposeAllIdleTasks();
        platform.disposeAllIdleTasks();
        cancelB();
        assert.equal(clearedIdle, 2);
        assert.equal(clearedTimers, 2);
        assert.equal(idleCallbacks.size, 0);
        assert.equal(timers.size, 0);
        assert.equal(calls, 0);
    } finally {
        platform.disposeAllIdleTasks();
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
        else delete globalThis.requestIdleCallback;
        if (origCancelRic) Object.defineProperty(globalThis, 'cancelIdleCallback', origCancelRic);
        else delete globalThis.cancelIdleCallback;
    }
});

test('scheduleIdleTask cancels pre-install handles on the original clock after a mid-flight clock swap', () => {
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origCancelRic = Object.getOwnPropertyDescriptor(globalThis, 'cancelIdleCallback');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;

    const makeClock = (startId) => {
        let nextId = startId;
        const idle = new Map();
        const timers = new Map();
        const clearedIdle = [];
        const clearedTimers = [];
        return {
            idle,
            timers,
            clearedIdle,
            clearedTimers,
            install() {
                globalThis.requestIdleCallback = (fn) => { const id = nextId++; idle.set(id, fn); return id; };
                globalThis.cancelIdleCallback = (id) => { clearedIdle.push(id); idle.delete(id); };
                globalThis.setTimeout = (fn) => { const id = nextId++; timers.set(id, fn); return id; };
                globalThis.clearTimeout = (id) => { clearedTimers.push(id); timers.delete(id); };
            },
        };
    };

    try {
        const nativeClock = makeClock(1);
        const fakeClock = makeClock(1_000_000_000_001);
        nativeClock.install();

        let preCalls = 0;
        const cancelPre = platform.scheduleIdleTask(() => { preCalls += 1; }, 200, 50);
        assert.equal(nativeClock.idle.size, 1);
        assert.equal(nativeClock.timers.size, 1);
        const [preIdleId] = nativeClock.idle.keys();
        const [preTimerId] = nativeClock.timers.keys();

        // Simulate Playwright `clock.install()` replacing timer globals mid-flight.
        fakeClock.install();
        let postCalls = 0;
        const cancelPost = platform.scheduleIdleTask(() => { postCalls += 1; }, 200, 50);
        const [postIdleId] = fakeClock.idle.keys();
        const [postTimerId] = fakeClock.timers.keys();
        assert.ok(postIdleId >= 1_000_000_000_001);
        assert.ok(postTimerId >= 1_000_000_000_001);

        // Cancelling the pre-install task must hit the original clock only, leaving fake clock intact.
        cancelPre();
        assert.deepEqual(nativeClock.clearedIdle, [preIdleId]);
        assert.deepEqual(nativeClock.clearedTimers, [preTimerId]);
        assert.deepEqual(fakeClock.clearedIdle, []);
        assert.deepEqual(fakeClock.clearedTimers, []);
        assert.equal(fakeClock.idle.size, 1);
        assert.equal(fakeClock.timers.size, 1);
        assert.equal(preCalls, 0);

        // Cancelling the post-install task hits the fake clock with its full >i32::MAX IDs.
        cancelPost();
        assert.deepEqual(fakeClock.clearedIdle, [postIdleId]);
        assert.deepEqual(fakeClock.clearedTimers, [postTimerId]);
        assert.equal(fakeClock.idle.size, 0);
        assert.equal(fakeClock.timers.size, 0);
        assert.equal(postCalls, 0);
    } finally {
        platform.disposeAllIdleTasks();
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
        else delete globalThis.requestIdleCallback;
        if (origCancelRic) Object.defineProperty(globalThis, 'cancelIdleCallback', origCancelRic);
        else delete globalThis.cancelIdleCallback;
    }
});

test('addFontFace deduplicates identical faces per FontFaceSet while allowing distinct bytes and retries after load failure', async () => {
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const origFontFaceDesc = Object.getOwnPropertyDescriptor(globalThis, 'FontFace');
    try {
        let shouldFail = false;
        const added = new Set();
        class MockFontFace {
            constructor(family, source, descriptors) {
                this.family = family;
                this.source = source;
                this.descriptors = descriptors;
            }
            load() {
                return shouldFail ? Promise.reject(new Error('decode error')) : Promise.resolve(this);
            }
        }
        const mockFonts = {
            add(face) { added.add(face); },
            has(face) { return added.has(face); },
            delete(face) { added.delete(face); },
        };
        Object.defineProperty(globalThis, 'FontFace', { value: MockFontFace, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'document', { value: { fonts: mockFonts }, configurable: true, writable: true });

        const bytesA = new Uint8Array([0x77, 0x4f, 0x46, 0x32, 1, 2, 3, 4]);
        const bytesB = new Uint8Array([0x77, 0x4f, 0x46, 0x32, 9, 8, 7, 6]);

        platform.addFontFace('Inter', bytesA, '400', 'normal');
        platform.addFontFace('Inter', new Uint8Array(bytesA), '400', 'normal');
        assert.equal(added.size, 1, 'identical face bytes must not be registered twice');

        platform.addFontFace('Inter', bytesB, '400', 'normal');
        assert.equal(added.size, 2, 'distinct bytes (e.g. subset upgrade) still register');

        platform.addFontFace('Inter', bytesA, '700', 'normal');
        assert.equal(added.size, 3, 'distinct weight descriptor still registers');

        shouldFail = true;
        const bytesC = new Uint8Array([0x77, 0x4f, 0x46, 0x32, 5, 5, 5, 5]);
        platform.addFontFace('RetryFont', bytesC, '400', 'normal');
        assert.equal(added.size, 4);
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(added.size, 3, 'failed FontFace is removed from document.fonts on rejection');
        shouldFail = false;
        platform.addFontFace('RetryFont', bytesC, '400', 'normal');
        assert.equal(added.size, 4, 'failed load clears dedup entry and allows clean retry');
    } finally {
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
        if (origFontFaceDesc) Object.defineProperty(globalThis, 'FontFace', origFontFaceDesc);
        else delete globalThis.FontFace;
    }
});

test('addFontFaceUrl registers deduplicated url() FontFace and notifies watchDocumentFonts on load', async () => {
    const origDocDesc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    const origFontFaceDesc = Object.getOwnPropertyDescriptor(globalThis, 'FontFace');
    try {
        const added = new Set();
        const listeners = new Set();
        let shouldFail = false;
        class MockFontFace {
            constructor(family, source, descriptors) {
                this.family = family;
                this.source = source;
                this.descriptors = descriptors;
            }
            load() {
                if (shouldFail) return Promise.reject(new Error('network error'));
                return Promise.resolve(this).then((face) => {
                    for (const fn of [...listeners]) fn({ fontfaces: [face] });
                    return face;
                });
            }
        }
        const mockFonts = {
            status: 'loaded',
            add(face) { added.add(face); },
            has(face) { return added.has(face); },
            delete(face) { added.delete(face); },
            addEventListener(type, fn) { if (type === 'loadingdone') listeners.add(fn); },
            removeEventListener(type, fn) { if (type === 'loadingdone') listeners.delete(fn); },
        };
        Object.defineProperty(globalThis, 'FontFace', { value: MockFontFace, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'document', { value: { fonts: mockFonts }, configurable: true, writable: true });

        let changes = 0;
        const dispose = platform.watchDocumentFonts(() => { changes += 1; });

        platform.addFontFaceUrl('Brand', 'fonts/brand "v1".woff2', '100 900', 'normal');
        platform.addFontFaceUrl('Brand', 'fonts/brand "v1".woff2', '100 900', 'normal');
        assert.equal(added.size, 1, 'duplicate CSS FontFace URL must be deduplicated');
        const [first] = [...added];
        assert.equal(first.source, 'url("fonts/brand \\"v1\\".woff2")');
        assert.deepEqual(first.descriptors, { weight: '100 900', style: 'normal' });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(changes, 1, 'addFontFaceUrl must notify watchDocumentFonts');

        // addFontFace with notify=true also notifies watchDocumentFonts (web-platform-text).
        platform.addFontFace('BrandBytes', new Uint8Array([1, 2, 3]), '400', 'normal', true);
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(changes, 2, 'addFontFace(..., notify=true) must notify watchDocumentFonts');

        // Failed URL load removes the face and allows retry.
        shouldFail = true;
        platform.addFontFaceUrl('RetryUrl', 'fonts/missing.woff2', '', '');
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(added.size, 2);
        shouldFail = false;
        platform.addFontFaceUrl('RetryUrl', 'fonts/missing.woff2', '', '');
        assert.equal(added.size, 3);
        dispose();
    } finally {
        if (origDocDesc) Object.defineProperty(globalThis, 'document', origDocDesc);
        else delete globalThis.document;
        if (origFontFaceDesc) Object.defineProperty(globalThis, 'FontFace', origFontFaceDesc);
        else delete globalThis.FontFace;
    }
});

test('viewport honors pre-mount RUNE_CARET_BLINK and live globalThis.rune.setCaretBlink (#13293)', async () => {
    const { doc, body } = installDom({ width: 390, height: 844 });
    const prevGlobal = globalThis.RUNE_CARET_BLINK;
    const hadSetterBefore = typeof globalThis.rune?.setCaretBlink === 'function';
    Object.defineProperty(globalThis, 'matchMedia', {
        value: () => Object.assign(new FakeEventTarget(), { matches: false }),
        configurable: true,
    });
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: () => ({ paddingTop: '0', paddingRight: '0', paddingBottom: '0', paddingLeft: '0', fontSize: '16px' }),
        configurable: true,
    });
    doc.hidden = false;
    doc.hasFocus = () => true;

    let disposeA = null;
    let disposeB = null;
    try {
        globalThis.RUNE_CARET_BLINK = 530;
        const canvasA = doc.createElement('canvas');
        body.append(canvasA);
        const eventsA = [];
        disposeA = platform.viewport(canvasA, (msg) => eventsA.push(JSON.parse(msg)), false);
        assert.equal(typeof globalThis.rune?.setCaretBlink, 'function');
        await Promise.resolve();
        assert.deepEqual(eventsA[0].caretBlink, { mode: 'period', onMs: 530, offMs: 530 });

        // Live updates broadcast to all mounted viewports and normalize accepted shapes.
        eventsA.length = 0;
        globalThis.rune.setCaretBlink(false);
        globalThis.rune.setCaretBlink(0);
        globalThis.rune.setCaretBlink({ on: 600, off: 400 });
        globalThis.rune.setCaretBlink({ on: 600, off: -1 });
        globalThis.rune.setCaretBlink('invalid');
        globalThis.rune.setCaretBlink({ on: 'bad' });
        globalThis.rune.setCaretBlink(700);
        assert.deepEqual(eventsA, [
            { kind: 'caret_blink', mode: 'off' },
            { kind: 'caret_blink', mode: 'off' },
            { kind: 'caret_blink', mode: 'period', onMs: 600, offMs: 400 },
            { kind: 'caret_blink', mode: 'off' },
            { kind: 'caret_blink', mode: 'period', onMs: 700, offMs: 700 },
        ]);

        // A second mounted island receives the latest live setting in its init snapshot.
        const canvasB = doc.createElement('canvas');
        body.append(canvasB);
        const eventsB = [];
        disposeB = platform.viewport(canvasB, (msg) => eventsB.push(JSON.parse(msg)), true);
        await Promise.resolve();
        assert.deepEqual(eventsB[0].caretBlink, { mode: 'period', onMs: 700, offMs: 700 });

        // Disposing one viewport keeps the global installed for the remaining viewport.
        disposeA();
        disposeA = null;
        assert.equal(typeof globalThis.rune?.setCaretBlink, 'function');

        eventsA.length = 0;
        eventsB.length = 0;
        globalThis.rune.setCaretBlink(null);
        assert.deepEqual(eventsA, []);
        assert.deepEqual(eventsB, [{ kind: 'caret_blink', mode: 'system' }]);

        // Disposing the last viewport removes globalThis.rune.setCaretBlink.
        disposeB();
        disposeB = null;
        if (!hadSetterBefore) assert.equal(globalThis.rune?.setCaretBlink, undefined);
    } finally {
        if (typeof globalThis.rune?.setCaretBlink === 'function') {
            globalThis.rune.setCaretBlink(null);
        }
        disposeA?.();
        disposeB?.();
        if (prevGlobal === undefined) delete globalThis.RUNE_CARET_BLINK;
        else globalThis.RUNE_CARET_BLINK = prevGlobal;
    }
});
