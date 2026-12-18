import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const webRs = fs.readFileSync(path.join(here, 'web.rs'), 'utf8');
const match = webRs.match(/WORKLET_PROCESSOR_JS:\s*&str\s*=\s*r#"([\s\S]*?)"#;/);
assert.ok(match, 'WORKLET_PROCESSOR_JS raw string must exist in web.rs');
const WORKLET_JS = match[1];

function loadProcessor() {
    let registeredName = null;
    let ProcessorCtor = null;
    const posted = [];
    class AudioWorkletProcessor {
        constructor() {
            this.port = {
                onmessage: null,
                postMessage(msg, transfer = []) {
                    posted.push({ msg, transfer });
                },
            };
        }
    }
    const ctx = vm.createContext({
        AudioWorkletProcessor,
        Float32Array,
        registerProcessor(name, ctor) {
            registeredName = name;
            ProcessorCtor = ctor;
        },
    });
    vm.runInContext(WORKLET_JS, ctx);
    assert.equal(registeredName, 'rune-audio-input-capture');
    assert.ok(ProcessorCtor);
    return { proc: new ProcessorCtor(), posted };
}

test('AudioWorkletProcessor bounds in-flight credits, counts drops, and recycles transferred buffers', () => {
    const { proc, posted } = loadProcessor();
    const quantum = new Float32Array(128);
    quantum.fill(0.25);

    // Fill all 16 credits without acks.
    for (let i = 0; i < 16; i++) {
        assert.equal(proc.process([[quantum]]), true);
    }
    assert.equal(posted.length, 16);
    assert.equal(proc._credits, 0);
    assert.equal(posted[0].msg.ch, 1);
    assert.equal(posted[0].msg.dropped, 0);
    assert.equal(posted[0].transfer.length, 1);
    assert.equal(posted[0].transfer[0], posted[0].msg.pcm.buffer);

    // Further quanta while 0 credits remain are dropped without posting.
    for (let i = 0; i < 4; i++) {
        assert.equal(proc.process([[quantum]]), true);
    }
    assert.equal(posted.length, 16);
    assert.equal(proc._dropped, 4 * 128);

    // Returning one credit with its original ArrayBuffer recycles the exact buffer and reports drops.
    const recycledBuf = posted[0].msg.pcm.buffer;
    proc.port.onmessage({ data: { type: 'ack', buf: recycledBuf } });
    assert.equal(proc._credits, 1);
    assert.equal(proc.process([[quantum]]), true);
    assert.equal(posted.length, 17);
    assert.equal(posted[16].msg.pcm.buffer, recycledBuf, 'returned buffer must be recycled');
    assert.equal(posted[16].msg.dropped, 4 * 128);
    assert.equal(proc._dropped, 0);

    // Mismatched pooled buffer (mono -> stereo) is discarded and stereo frames interleave cleanly.
    proc.port.onmessage({ data: { type: 'ack', buf: recycledBuf } });
    const left = new Float32Array([0.1, 0.2]);
    const right = new Float32Array([0.3, 0.4]);
    assert.equal(proc.process([[left, right]]), true);
    assert.equal(posted.length, 18);
    assert.equal(posted[17].msg.ch, 2);
    assert.notEqual(posted[17].msg.pcm.buffer, recycledBuf);
    assert.ok(Math.abs(posted[17].msg.pcm[0] - 0.1) < 1e-6);
    assert.ok(Math.abs(posted[17].msg.pcm[1] - 0.3) < 1e-6);
    assert.ok(Math.abs(posted[17].msg.pcm[2] - 0.2) < 1e-6);
    assert.ok(Math.abs(posted[17].msg.pcm[3] - 0.4) < 1e-6);

    // Spurious extra acks cannot exceed MAX_IN_FLIGHT (16) credits or pool entries.
    for (let i = 0; i < 40; i++) {
        proc.port.onmessage({ data: { type: 'ack', buf: new ArrayBuffer(16) } });
    }
    assert.equal(proc._credits, 16);
    assert.equal(proc._pool.length, 16);

    // Plain string "ack" works without a buffer and "stop" empties pool and terminates process().
    proc.port.onmessage({ data: 'ack' });
    assert.equal(proc._credits, 16);
    proc.port.onmessage({ data: 'stop' });
    assert.equal(proc._pool.length, 0);
    assert.equal(proc.process([[quantum]]), false);
    assert.equal(posted.length, 18);
});

test('resume timeout race clears timers on resolve/reject, aborts on cancel, and ignores late rejection', async () => {
    function makeTimerHarness() {
        let nextId = 1;
        const active = new Map();
        const cleared = [];
        return {
            active,
            cleared,
            setTimeout(fn) {
                const id = nextId++;
                active.set(id, fn);
                return id;
            },
            clearTimeout(id) {
                cleared.push(id);
                active.delete(id);
            },
        };
    }
    async function raceResume(timers, resumePromise, onAbortHook) {
        let timerId = null;
        const timeoutPromise = new Promise((_resolve, reject) => {
            onAbortHook?.(() => reject({ name: 'AbortError', message: 'audio input stopped during startup' }));
            timerId = timers.setTimeout(() => reject({ name: 'TimeoutError', message: 'after 3000 ms' }));
        });
        try {
            await Promise.race([resumePromise, timeoutPromise]);
            return { ok: true };
        } catch (err) {
            return { ok: false, err };
        } finally {
            if (timerId !== null) timers.clearTimeout(timerId);
        }
    }

    // 1. Resolve clears timer immediately.
    const t1 = makeTimerHarness();
    let res1;
    const p1 = raceResume(t1, new Promise(r => { res1 = r; }));
    assert.equal(t1.active.size, 1);
    res1();
    assert.deepEqual(await p1, { ok: true });
    assert.equal(t1.active.size, 0);
    assert.equal(t1.cleared.length, 1);

    // 2. Timeout rejects with TimeoutError, clears timer, and swallows late resume rejection.
    const t2 = makeTimerHarness();
    let rej2;
    const p2 = raceResume(t2, new Promise((_r, j) => { rej2 = j; }));
    const [fire] = t2.active.values();
    fire();
    const out2 = await p2;
    assert.equal(out2.ok, false);
    assert.equal(out2.err.name, 'TimeoutError');
    assert.equal(t2.active.size, 0);
    rej2(new Error('late rejection'));
    await Promise.resolve();

    // 3. Teardown abort hook cancels pending resume immediately and clears timer.
    const t3 = makeTimerHarness();
    let abort3;
    const p3 = raceResume(t3, new Promise(() => {}), fn => { abort3 = fn; });
    abort3();
    const out3 = await p3;
    assert.equal(out3.ok, false);
    assert.equal(out3.err.name, 'AbortError');
    assert.equal(t3.active.size, 0);
});

test('malformed worklet messages always emit exactly one plain ack and restore credits', () => {
    const { proc, posted } = loadProcessor();
    const quantum = new Float32Array(128);
    for (let i = 0; i < 16; i++) {
        assert.equal(proc.process([[quantum]]), true);
    }
    assert.equal(proc._credits, 0);

    // Mirrors `dom.rs` `onmessage` + `AckGuard`: arms before reading `ev.data` and sends plain
    // `"ack"` on any malformed payload or `{ type: "ack", buf }` once PCM is copied.
    const sentAcks = [];
    const postAck = (buf) => {
        const msg = buf ? { type: 'ack', buf } : 'ack';
        sentAcks.push(msg);
        proc.port.onmessage({ data: msg });
    };
    const handleMessage = (ev) => {
        let acked = false;
        const send = (buf) => {
            assert.equal(acked, false, 'AckGuard must never send twice');
            acked = true;
            postAck(buf ?? null);
        };
        try {
            if (ev === null || (typeof ev !== 'object' && typeof ev !== 'function')) return;
            const data = ev.data;
            if (!data || typeof data !== 'object') return;
            if (!(data.pcm instanceof Float32Array)) return;
            send(data.pcm.buffer);
        } finally {
            if (!acked) send(null);
        }
    };

    const malformed = [
        null,
        undefined,
        'not-an-event',
        {},
        { data: null },
        { data: undefined },
        { data: 42 },
        { data: {} },
        { data: { ch: 1, pcm: null } },
        { data: { ch: 1, pcm: 'not-a-float32-array' } },
        { data: { ch: 1, pcm: new Uint8Array(8), dropped: 128 } },
    ];
    for (const ev of malformed) {
        handleMessage(ev);
    }
    assert.equal(sentAcks.length, malformed.length);
    assert.ok(sentAcks.every((m) => m === 'ack'), 'malformed packets must emit plain "ack"');
    assert.equal(proc._credits, malformed.length);

    // Valid packets replenish the remaining credits and transfer their ArrayBuffer back once.
    for (let i = 0; i < 16 - malformed.length; i++) {
        handleMessage({ data: posted[i].msg });
    }
    assert.equal(sentAcks.length, 16);
    assert.equal(proc._credits, 16);
    assert.equal(proc._pool.length, 16 - malformed.length);
});

test('resume suppresses unhandled rejection on early cancel and setTimeout failure', async () => {
    const unhandled = [];
    const onUnhandled = (err) => unhandled.push(err);
    process.on('unhandledRejection', onUnhandled);
    try {
        async function awaitResume(resumePromise, { stopped = false, failTimer = false } = {}) {
            // Mirrors `suppress_unhandled_rejection(&resume_promise)` via `Promise.then(noop, noop)`.
            const noop = () => {};
            resumePromise.then(noop, noop);
            if (stopped) return { ok: false, reason: 'stopped' };
            let timerId = null;
            let scheduleFailed = false;
            const timeoutPromise = new Promise((_resolve, reject) => {
                if (failTimer) {
                    scheduleFailed = true;
                    return;
                }
                timerId = setTimeout(() => reject(new Error('timeout')), 3000);
            });
            try {
                if (scheduleFailed) return { ok: false, reason: 'schedule_failed' };
                await Promise.race([resumePromise, timeoutPromise]);
                return { ok: true };
            } catch (err) {
                return { ok: false, reason: err.message };
            } finally {
                if (timerId !== null) clearTimeout(timerId);
            }
        }

        const r1 = await awaitResume(Promise.reject(new Error('cancelled-late')), { stopped: true });
        assert.deepEqual(r1, { ok: false, reason: 'stopped' });

        const r2 = await awaitResume(Promise.reject(new Error('timer-failed-late')), { failTimer: true });
        assert.deepEqual(r2, { ok: false, reason: 'schedule_failed' });

        // Normal rejection still surfaces to the caller when not cancelled.
        const r3 = await awaitResume(Promise.reject(new Error('real-error')));
        assert.deepEqual(r3, { ok: false, reason: 'real-error' });

        await new Promise((r) => setImmediate(r));
        assert.deepEqual(unhandled, []);
    } finally {
        process.off('unhandledRejection', onUnhandled);
    }
});
