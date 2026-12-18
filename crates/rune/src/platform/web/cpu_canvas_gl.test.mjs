import assert from 'node:assert/strict';
import test from 'node:test';

import {
    FRAGMENT_SHADER,
    VERTEX_SHADER,
    allowWebgl2,
    createGlUploader,
    disposeGlUploader,
    isGlLost,
    uploadGlRects,
} from './cpu_canvas_gl.js';

function makeMockGl(opts = {}) {
    const {
        failVs = false,
        failFs = false,
        failLink = false,
        lost = false,
        maxTextureSize = 4096,
        throwOnUpload = false,
        staleErrors = [],
        errorAfterStorage = 0,
        errorAfterUpload = 0,
    } = opts;
    const errorQueue = [...staleErrors];
    let getErrorCalls = 0;

    let nextId = 1;
    let isLost = lost;
    const calls = [];
    const pixelStore = new Map();
    const uniforms = new Map();
    const deleted = { shaders: [], programs: [], vaos: [], textures: [] };
    let loseContextCalls = 0;
    let texData = null;
    let texW = 0;
    let texH = 0;
    let viewport = null;
    const uploads = [];
    const draws = [];

    const gl = {
        VERTEX_SHADER: 0x8b31,
        FRAGMENT_SHADER: 0x8b30,
        COMPILE_STATUS: 0x8b81,
        LINK_STATUS: 0x8b82,
        TEXTURE_2D: 0x0de1,
        TEXTURE0: 0x84c0,
        TEXTURE_MIN_FILTER: 0x2801,
        TEXTURE_MAG_FILTER: 0x2800,
        TEXTURE_WRAP_S: 0x2802,
        TEXTURE_WRAP_T: 0x2803,
        NEAREST: 0x2600,
        CLAMP_TO_EDGE: 0x812f,
        RGBA8: 0x8058,
        RGBA: 0x1908,
        UNSIGNED_BYTE: 0x1401,
        UNPACK_ALIGNMENT: 0x0cf5,
        UNPACK_ROW_LENGTH: 0x0cf2,
        UNPACK_SKIP_ROWS: 0x0cf3,
        UNPACK_SKIP_PIXELS: 0x0cf4,
        UNPACK_FLIP_Y_WEBGL: 0x9240,
        UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241,
        NO_ERROR: 0,
        OUT_OF_MEMORY: 0x0505,
        MAX_TEXTURE_SIZE: 0x0d33,
        TRIANGLES: 0x0004,

        getError: () => {
            getErrorCalls++;
            return errorQueue.length > 0 ? errorQueue.shift() : 0;
        },
        isContextLost: () => isLost,
        setLost: (v) => { isLost = v; },
        getParameter: (p) => (p === 0x0d33 ? maxTextureSize : null),
        createShader: (type) => ({ kind: 'shader', type, id: nextId++ }),
        shaderSource: (s, src) => { s.src = src; },
        compileShader: (s) => { s.compiled = true; },
        getShaderParameter: (s, p) => {
            if (p !== 0x8b81) return false;
            if (s.type === 0x8b31 && failVs) return false;
            if (s.type === 0x8b30 && failFs) return false;
            return true;
        },
        deleteShader: (s) => { deleted.shaders.push(s.id); },
        createProgram: () => ({ kind: 'program', id: nextId++, shaders: [] }),
        attachShader: (p, s) => { p.shaders.push(s.id); },
        linkProgram: (p) => { p.linked = true; },
        getProgramParameter: (_p, pname) => (pname === 0x8b82 ? !failLink : false),
        deleteProgram: (p) => { deleted.programs.push(p.id); },
        createVertexArray: () => ({ kind: 'vao', id: nextId++ }),
        bindVertexArray: (v) => { calls.push(['bindVertexArray', v?.id]); },
        deleteVertexArray: (v) => { deleted.vaos.push(v.id); },
        getUniformLocation: (_p, name) => ({ name }),
        useProgram: (p) => { calls.push(['useProgram', p?.id]); },
        activeTexture: (u) => { calls.push(['activeTexture', u]); },
        uniform1i: (loc, v) => { uniforms.set(loc.name, v); },
        uniform1f: (loc, v) => { uniforms.set(loc.name, v); },
        createTexture: () => ({ kind: 'tex', id: nextId++ }),
        bindTexture: (t, tex) => { calls.push(['bindTexture', t, tex?.id]); },
        texParameteri: (t, p, v) => { calls.push(['texParameteri', t, p, v]); },
        deleteTexture: (tex) => { deleted.textures.push(tex.id); },
        texStorage2D: (target, levels, internalFormat, w, h) => {
            calls.push(['texStorage2D', target, levels, internalFormat, w, h]);
            texW = w;
            texH = h;
            texData = new Uint8Array(w * h * 4);
            texData.fill(0xee);
            if (errorAfterStorage) errorQueue.push(errorAfterStorage);
        },
        viewport: (x, y, w, h) => { viewport = [x, y, w, h]; },
        pixelStorei: (pname, val) => { pixelStore.set(pname, val); },
        texSubImage2D: (target, level, xoff, yoff, w, h, format, type, src) => {
            if (throwOnUpload) throw new Error('upload boom');
            const rowLength = pixelStore.get(0x0cf2) || w;
            const skipPixels = pixelStore.get(0x0cf4) || 0;
            const skipRows = pixelStore.get(0x0cf3) || 0;
            uploads.push({
                target, level, xoff, yoff, w, h, format, type, src,
                rowLength, skipPixels, skipRows,
                alignment: pixelStore.get(0x0cf5),
                premul: pixelStore.get(0x9241),
                flipY: pixelStore.get(0x9240),
            });
            for (let row = 0; row < h; row++) {
                const s0 = ((skipRows + row) * rowLength + skipPixels) * 4;
                const d0 = ((yoff + row) * texW + xoff) * 4;
                texData.set(src.subarray(s0, s0 + w * 4), d0);
            }
            if (errorAfterUpload) errorQueue.push(errorAfterUpload);
        },
        drawArrays: (mode, first, count) => { draws.push([mode, first, count]); },
        getExtension: (name) => name === 'WEBGL_lose_context' ? { loseContext: () => { loseContextCalls++; } } : null,
        _inspect: () => ({
            calls, pixelStore, uniforms, deleted, loseContextCalls,
            texData, texW, texH, viewport, uploads, draws, getErrorCalls,
        }),
    };
    return gl;
}

function makeMockCanvas(glOrFn) {
    const listeners = new Map();
    const contextCalls = [];
    const canvas = {
        getContext(type, opts) {
            contextCalls.push({ type, opts });
            return typeof glOrFn === 'function' ? glOrFn(type, opts) : glOrFn;
        },
        addEventListener(type, fn) {
            listeners.set(type, fn);
        },
        removeEventListener(type, fn) {
            if (listeners.get(type) === fn) listeners.delete(type);
        },
        dispatch(type, ev = {}) {
            const fn = listeners.get(type);
            if (fn) fn(ev);
        },
        _listeners: listeners,
        _contextCalls: contextCalls,
    };
    return canvas;
}

test('createGlUploader honors context options, opaque/transparent alpha floor, and RUNE_CPU_GL escape hatch', () => {
    const glOpaque = makeMockGl();
    const canvasOpaque = makeMockCanvas(glOpaque);
    const stOpaque = createGlUploader(canvasOpaque, false);
    assert.ok(stOpaque);
    assert.equal(canvasOpaque._contextCalls.length, 1);
    assert.deepEqual(canvasOpaque._contextCalls[0], {
        type: 'webgl2',
        opts: {
            alpha: false,
            antialias: false,
            depth: false,
            stencil: false,
            preserveDrawingBuffer: false,
            premultipliedAlpha: true,
            powerPreference: 'low-power',
        },
    });
    assert.equal(glOpaque._inspect().uniforms.get('u_tex'), 0);
    assert.equal(glOpaque._inspect().uniforms.get('u_alpha_floor'), 1.0);
    assert.equal(canvasOpaque._listeners.has('webglcontextlost'), true);

    const glTrans = makeMockGl();
    const stTrans = createGlUploader(makeMockCanvas(glTrans), true);
    assert.ok(stTrans);
    assert.equal(glTrans._inspect().uniforms.get('u_alpha_floor'), 0.0);

    const prev = globalThis.RUNE_CPU_GL;
    try {
        for (const disabled of [false, 'off', '0']) {
            globalThis.RUNE_CPU_GL = disabled;
            const c = makeMockCanvas(() => { throw new Error('must not call getContext'); });
            assert.equal(createGlUploader(c, false), null);
        }
    } finally {
        if (prev === undefined) delete globalThis.RUNE_CPU_GL;
        else globalThis.RUNE_CPU_GL = prev;
    }

    assert.equal(createGlUploader(makeMockCanvas(null), false), null);
    assert.equal(createGlUploader(makeMockCanvas(() => { throw new Error('blocked'); }), false), null);
    assert.equal(createGlUploader(makeMockCanvas(makeMockGl({ lost: true })), false), null);
});

test('createGlUploader cleans up shaders, program, and context on compile/link failure', () => {
    for (const cfg of [{ failVs: true }, { failFs: true }, { failLink: true }]) {
        const gl = makeMockGl(cfg);
        assert.equal(createGlUploader(makeMockCanvas(gl), false), null);
        const info = gl._inspect();
        assert.ok(info.deleted.shaders.length >= 1);
        if (cfg.failLink) assert.equal(info.deleted.programs.length, 1);
        assert.equal(info.loseContextCalls, 1);
    }
});

test('uploadGlRects allocates immutable RGBA8 texture, forces full upload on alloc/resize, and batches partial rects', () => {
    const gl = makeMockGl();
    const state = createGlUploader(makeMockCanvas(gl), false);
    const w = 6;
    const h = 4;
    const bgra = new Uint8Array(w * h * 4);
    for (let i = 0; i < bgra.length; i++) bgra[i] = i & 0xff;

    // Initial call with empty rects still allocates and forces full upload.
    assert.equal(uploadGlRects(state, bgra, w, h, new Uint32Array(0), false), true);
    let info = gl._inspect();
    assert.deepEqual(info.viewport, [0, 0, w, h]);
    assert.equal(info.uniforms.get('u_height'), h);
    assert.equal(info.uploads.length, 1);
    assert.equal(info.uploads[0].xoff, 0);
    assert.equal(info.uploads[0].yoff, 0);
    assert.equal(info.uploads[0].w, w);
    assert.equal(info.uploads[0].h, h);
    assert.deepEqual(info.texData, bgra);
    assert.equal(info.draws.length, 1);
    assert.equal(info.pixelStore.get(gl.UNPACK_ROW_LENGTH), 0);
    assert.equal(info.pixelStore.get(gl.UNPACK_SKIP_PIXELS), 0);

    // Empty rects after allocation triggers zero uploads and zero draws.
    assert.equal(uploadGlRects(state, bgra, w, h, new Uint32Array(0), false), true);
    assert.equal(info.uploads.length, 1);
    assert.equal(info.draws.length, 1);

    // Multi-rect batch: two valid rects + one out-of-bounds rect, zero-copy row-aligned views, single draw.
    const next = new Uint8Array(bgra);
    const setPx = (buf, x, y, v) => buf.set(v, (y * w + x) * 4);
    setPx(next, 2, 1, [10, 20, 30, 255]);
    setPx(next, 3, 1, [40, 50, 60, 255]);
    setPx(next, 5, 3, [70, 80, 90, 255]);
    setPx(next, 0, 0, [99, 99, 99, 255]); // outside dirty rects -> must stay old in texture
    const rects = new Uint32Array([2, 1, 2, 1, 5, 3, 1, 1, 4, 4, 2, 1, 0, 0, 0, 2]);
    assert.equal(uploadGlRects(state, next, w, h, rects, false), true);
    assert.equal(info.uploads.length, 3);
    assert.equal(info.draws.length, 2);
    const u1 = info.uploads[1];
    assert.equal(u1.src.buffer, next.buffer);
    assert.equal(u1.src.byteOffset, 1 * w * 4);
    assert.equal(u1.src.byteLength, 1 * w * 4);
    assert.equal(u1.rowLength, w);
    assert.equal(u1.skipPixels, 2);
    assert.equal(u1.skipRows, 0);
    assert.equal(u1.premul, false);
    assert.equal(u1.flipY, false);
    assert.deepEqual([...info.texData.subarray(0, 4)], [0, 1, 2, 3]);
    assert.deepEqual([...info.texData.subarray((1 * w + 2) * 4, (1 * w + 4) * 4)], [10, 20, 30, 255, 40, 50, 60, 255]);
    assert.deepEqual([...info.texData.subarray((3 * w + 5) * 4, (3 * w + 6) * 4)], [70, 80, 90, 255]);

    // Resize deletes old texture and forces full upload even when a small rect is passed.
    const w2 = 3;
    const h2 = 2;
    const small = new Uint8Array(w2 * h2 * 4).fill(7);
    assert.equal(uploadGlRects(state, small, w2, h2, new Uint32Array([0, 0, 1, 1]), false), true);
    info = gl._inspect();
    assert.equal(info.deleted.textures.length, 1);
    assert.deepEqual(info.viewport, [0, 0, w2, h2]);
    assert.equal(info.uniforms.get('u_height'), h2);
    assert.deepEqual(info.texData, small);
    assert.equal(info.draws.length, 3);

    // Exceeding MAX_TEXTURE_SIZE or throwing during upload fails cleanly for 2D fallback.
    const bigGl = makeMockGl({ maxTextureSize: 8 });
    const bigState = createGlUploader(makeMockCanvas(bigGl), false);
    assert.equal(uploadGlRects(bigState, new Uint8Array(16 * 4 * 4), 16, 4, new Uint32Array(0), true), false);
    const badGl = makeMockGl({ throwOnUpload: true });
    const badCanvas = makeMockCanvas(badGl);
    const badState = createGlUploader(badCanvas, false);
    assert.equal(uploadGlRects(badState, new Uint8Array(2 * 2 * 4), 2, 2, new Uint32Array(0), true), false);
    assert.equal(badState.lost, false, 'upload exception on healthy context must not mark state.lost');
    disposeGlUploader(badState, badCanvas);
    assert.equal(badGl._inspect().loseContextCalls, 1, 'healthy context still gets loseContext() on dispose');
});

test('uploadGlRects copies SharedArrayBuffer views into non-shared scratch and shrinks on resize', () => {
    const gl = makeMockGl();
    const state = createGlUploader(makeMockCanvas(gl), false);
    const sab = new SharedArrayBuffer(4 * 4 * 4);
    const view = new Uint8Array(sab);
    for (let i = 0; i < view.length; i++) view[i] = (i * 3) & 0xff;

    assert.equal(uploadGlRects(state, view, 4, 4, new Uint32Array(0), true), true);
    const firstScratch = state.scratch;
    assert.ok(firstScratch instanceof Uint8Array);
    assert.equal(firstScratch.buffer instanceof SharedArrayBuffer, false);
    assert.equal(gl._inspect().uploads[0].src.buffer instanceof SharedArrayBuffer, false);
    assert.deepEqual(gl._inspect().texData, new Uint8Array(view));

    // Smaller dirty rect at the same canvas size reuses the existing scratch buffer.
    assert.equal(uploadGlRects(state, view, 4, 4, new Uint32Array([1, 1, 2, 1]), false), true);
    assert.equal(state.scratch.buffer, firstScratch.buffer);
    assert.equal(state.scratch.byteLength, 4 * 4 * 4);

    // Shrinking the canvas releases the oversized scratch buffer and reallocates to the smaller size.
    const smallSab = new SharedArrayBuffer(2 * 2 * 4);
    const smallView = new Uint8Array(smallSab);
    smallView.fill(9);
    assert.equal(uploadGlRects(state, smallView, 2, 2, new Uint32Array(0), false), true);
    assert.ok(state.scratch instanceof Uint8Array);
    assert.notEqual(state.scratch.buffer, firstScratch.buffer);
    assert.equal(state.scratch.byteLength, 2 * 2 * 4);
    assert.deepEqual(gl._inspect().texData, new Uint8Array(smallView));

    // Shrinking further with a non-shared view drops scratch completely.
    const tiny = new Uint8Array(1 * 1 * 4).fill(5);
    assert.equal(uploadGlRects(state, tiny, 1, 1, new Uint32Array(0), false), true);
    assert.equal(state.scratch, null);
});

test('webglcontextlost and disposeGlUploader clean up cleanly and idempotently', () => {
    const gl = makeMockGl();
    const canvas = makeMockCanvas(gl);
    const state = createGlUploader(canvas, false);
    const buf = new Uint8Array(2 * 2 * 4).fill(42);
    assert.equal(uploadGlRects(state, buf, 2, 2, new Uint32Array(0), true), true);
    assert.ok(state.tex);

    // webglcontextlost prevents default and causes uploadGlRects to return false.
    let prevented = false;
    canvas.dispatch('webglcontextlost', { preventDefault: () => { prevented = true; } });
    assert.equal(prevented, true);
    assert.equal(uploadGlRects(state, buf, 2, 2, new Uint32Array(0), false), false);

    // dispose after loss removes listener and deletes resources without calling loseContext again.
    disposeGlUploader(state, canvas);
    assert.equal(canvas._listeners.has('webglcontextlost'), false);
    assert.equal(gl._inspect().deleted.vaos.length, 1);
    assert.equal(gl._inspect().deleted.programs.length, 1);
    assert.equal(gl._inspect().loseContextCalls, 0);
    disposeGlUploader(state, canvas); // idempotent

    // dispose on a healthy context calls WEBGL_lose_context.loseContext() once.
    const gl2 = makeMockGl();
    const canvas2 = makeMockCanvas(gl2);
    const state2 = createGlUploader(canvas2, false);
    disposeGlUploader(state2, canvas2);
    assert.equal(gl2._inspect().loseContextCalls, 1);
    disposeGlUploader(state2, canvas2);
    assert.equal(gl2._inspect().loseContextCalls, 1);
});

test('fullscreen triangle and texelFetch fragment shader map all four screen corners and BGRA swizzle accurately', () => {
    assert.match(VERTEX_SHADER, /gl_VertexID/);
    assert.match(FRAGMENT_SHADER, /texelFetch\(u_tex,\s*coord,\s*0\)/);
    assert.match(FRAGMENT_SHADER, /vec4\(c\.b,\s*c\.g,\s*c\.r,\s*max\(c\.a,\s*u_alpha_floor\)\)/);

    const verts = [0, 1, 2].map((id) => [id === 1 ? 3.0 : -1.0, id === 2 ? 3.0 : -1.0]);
    const cross = (a, b, c) => (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    assert.ok(cross(verts[0], verts[1], verts[2]) > 0, 'CCW winding');
    for (const corner of [[-1, -1], [1, -1], [-1, 1], [1, 1]]) {
        assert.ok(cross(verts[0], verts[1], corner) >= 0);
        assert.ok(cross(verts[1], verts[2], corner) >= 0);
        assert.ok(cross(verts[2], verts[0], corner) >= 0);
    }

    const w = 100;
    const h = 50;
    const fetchCoord = (fx, fy) => [Math.trunc(fx), h - 1 - Math.trunc(fy)];
    assert.deepEqual(fetchCoord(0.5, 0.5), [0, h - 1]);           // bottom-left -> bottom row
    assert.deepEqual(fetchCoord(w - 0.5, 0.5), [w - 1, h - 1]);   // bottom-right
    assert.deepEqual(fetchCoord(0.5, h - 0.5), [0, 0]);           // top-left -> top row
    assert.deepEqual(fetchCoord(w - 0.5, h - 0.5), [w - 1, 0]);   // top-right

    // BGRA -> RGBA swizzle with u_alpha_floor
    const shade = ([b, g, r, a], alphaFloor) => [r, g, b, Math.max(a, alphaFloor)];
    assert.deepEqual(shade([0.1, 0.2, 0.3, 0.4], 1.0), [0.3, 0.2, 0.1, 1.0]); // opaque forces 1.0
    assert.deepEqual(shade([0.1, 0.2, 0.3, 0.4], 0.0), [0.3, 0.2, 0.1, 0.4]); // transparent keeps premul alpha
});

test('createGlUploader remains enabled when RUNE_CPU_GL is unset or true (CpuFirst::Only is gated in Rust)', () => {
    const prev = globalThis.RUNE_CPU_GL;
    try {
        delete globalThis.RUNE_CPU_GL;
        assert.ok(createGlUploader(makeMockCanvas(makeMockGl()), false));
        globalThis.RUNE_CPU_GL = true;
        assert.ok(createGlUploader(makeMockCanvas(makeMockGl()), false));
    } finally {
        if (prev === undefined) delete globalThis.RUNE_CPU_GL;
        else globalThis.RUNE_CPU_GL = prev;
    }
});

test('webglcontextlost invokes onLost callback once and isGlLost detects loss even on empty damage', () => {
    const gl = makeMockGl();
    const canvas = makeMockCanvas(gl);
    let lostCalls = 0;
    const state = createGlUploader(canvas, false, () => { lostCalls++; });
    const buf = new Uint8Array(4 * 4 * 4);
    assert.equal(isGlLost(state), false);
    assert.equal(uploadGlRects(state, buf, 4, 4, new Uint32Array(0), true), true);

    canvas.dispatch('webglcontextlost', { preventDefault() {} });
    canvas.dispatch('webglcontextlost', { preventDefault() {} });
    assert.equal(lostCalls, 1);
    assert.equal(isGlLost(state), true);
    assert.equal(uploadGlRects(state, buf, 4, 4, new Uint32Array(0), false), false);

    // Silent loss reported via gl.isContextLost() without DOM event is also caught on empty damage.
    const gl2 = makeMockGl();
    const state2 = createGlUploader(makeMockCanvas(gl2), false);
    assert.equal(uploadGlRects(state2, buf, 4, 4, new Uint32Array(0), true), true);
    gl2.setLost(true);
    assert.equal(isGlLost(state2), true);
    assert.equal(uploadGlRects(state2, buf, 4, 4, new Uint32Array(0), false), false);
});

test('uploadGlRects checks non-throwing getError() on alloc/resize only, draining stale errors first', () => {
    const buf = new Uint8Array(4 * 4 * 4);

    // Stale pre-existing error is drained before texStorage2D so a healthy alloc still succeeds.
    const staleGl = makeMockGl({ staleErrors: [0x0500] });
    const staleState = createGlUploader(makeMockCanvas(staleGl), false);
    assert.equal(uploadGlRects(staleState, buf, 4, 4, new Uint32Array(0), true), true);
    const errCallsAfterAlloc = staleGl._inspect().getErrorCalls;
    assert.ok(errCallsAfterAlloc >= 3);

    // Steady-state partial rect upload must NOT call getError() (avoids GPU sync stall).
    assert.equal(uploadGlRects(staleState, buf, 4, 4, new Uint32Array([0, 0, 2, 2]), false), true);
    assert.equal(staleGl._inspect().getErrorCalls, errCallsAfterAlloc);

    // GL_OUT_OF_MEMORY on texStorage2D fails cleanly, deletes texture, and skips drawArrays.
    const oomGl = makeMockGl({ errorAfterStorage: 0x0505 });
    const oomCanvas = makeMockCanvas(oomGl);
    const oomState = createGlUploader(oomCanvas, false);
    assert.equal(uploadGlRects(oomState, buf, 4, 4, new Uint32Array(0), true), false);
    assert.equal(oomState.tex, null);
    assert.equal(oomState.lost, false);
    assert.equal(oomGl._inspect().deleted.textures.length, 1);
    assert.equal(oomGl._inspect().draws.length, 0);
    disposeGlUploader(oomState, oomCanvas);
    assert.equal(oomGl._inspect().loseContextCalls, 1);

    // Non-throwing GL error on initial full texSubImage2D fails cleanly and skips drawArrays.
    const upErrGl = makeMockGl({ errorAfterUpload: 0x0502 });
    const upErrState = createGlUploader(makeMockCanvas(upErrGl), false);
    assert.equal(uploadGlRects(upErrState, buf, 4, 4, new Uint32Array(0), true), false);
    assert.equal(upErrGl._inspect().draws.length, 0);
});

test('allowWebgl2 skips Gecko/Firefox, allows Chromium/WebKit/empty UA, and honors RUNE_CPU_GL overrides', () => {
    const geckoUas = [
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:162.0) Gecko/20100101 Firefox/162.0',
        'Mozilla/5.0 (X11; Linux x86_64; rv:162.0) Gecko/20100101 Firefox/162.0',
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:162.0) Gecko/20100101 Firefox/162.0',
        'Mozilla/5.0 (Android 15; Mobile; rv:162.0) Gecko/162.0 Firefox/162.0',
        'Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Thunderbird/128.0',
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) (KHTML, like Gecko) Firefox/162.0',
    ];
    for (const ua of geckoUas) {
        assert.equal(allowWebgl2(ua, undefined), false, `expected Gecko UA rejected: ${ua}`);
        assert.equal(allowWebgl2(ua, true), true, `expected RUNE_CPU_GL=true override: ${ua}`);
        assert.equal(allowWebgl2(ua, 'on'), true, `expected RUNE_CPU_GL="on" override: ${ua}`);
        assert.equal(allowWebgl2(ua, '1'), true, `expected RUNE_CPU_GL="1" override: ${ua}`);
    }

    const allowedUas = [
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36',
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36 Edg/148.0.0.0',
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/132.0 Mobile/15E148 Safari/605.1.15',
        'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Electron/33.0.0 Safari/537.36',
        '',
        null,
        undefined,
    ];
    for (const ua of allowedUas) {
        assert.equal(allowWebgl2(ua, undefined), true, `expected UA allowed: ${String(ua)}`);
        assert.equal(allowWebgl2(ua, false), false, `expected RUNE_CPU_GL=false override: ${String(ua)}`);
        assert.equal(allowWebgl2(ua, 'off'), false, `expected RUNE_CPU_GL="off" override: ${String(ua)}`);
        assert.equal(allowWebgl2(ua, '0'), false, `expected RUNE_CPU_GL="0" override: ${String(ua)}`);
    }

    // createGlUploader returns null on Firefox without ever calling getContext('webgl2').
    const prev = globalThis.RUNE_CPU_GL;
    try {
        delete globalThis.RUNE_CPU_GL;
        const ffCanvas = makeMockCanvas(makeMockGl());
        assert.equal(createGlUploader(ffCanvas, false, null, geckoUas[0]), null);
        assert.equal(ffCanvas._contextCalls.length, 0, 'Gecko must never allocate a WebGL2 context');

        const chromeCanvas = makeMockCanvas(makeMockGl());
        assert.ok(createGlUploader(chromeCanvas, false, null, allowedUas[0]));
        assert.equal(chromeCanvas._contextCalls.length, 1);

        const safariCanvas = makeMockCanvas(makeMockGl());
        assert.ok(createGlUploader(safariCanvas, false, null, allowedUas[2]));
        assert.equal(safariCanvas._contextCalls.length, 1);

        // Explicit opt-in override still allows forcing WebGL2 on Firefox (for benchmarking/tests).
        globalThis.RUNE_CPU_GL = true;
        const forcedCanvas = makeMockCanvas(makeMockGl());
        assert.ok(createGlUploader(forcedCanvas, false, null, geckoUas[0]));
        assert.equal(forcedCanvas._contextCalls.length, 1);
    } finally {
        if (prev === undefined) delete globalThis.RUNE_CPU_GL;
        else globalThis.RUNE_CPU_GL = prev;
    }
});
