// WebGL2 `texSubImage2D` dirty-rect uploader for `CpuCanvas` (`cpu_canvas/gl.rs`).
//
// Uploads tightly packed top-down premultiplied sRGB BGRA8 slices directly from Wasm linear memory
// into a single persistent immutable `RGBA8` texture and presents one fullscreen triangle whose
// fragment shader performs an exact 1:1 `texelFetch` with `.bgra` swizzle and optional opaque
// alpha forcing (`premultipliedAlpha: true`, `preserveDrawingBuffer: false`).
//
// Never retains `bgraBytes` or `rects` across calls because `wasm-bindgen` hands JS transient
// views into `WebAssembly.Memory` that detach on `memory.grow`.

export const VERTEX_SHADER = `#version 300 es
void main() {
    int id = gl_VertexID;
    float x = (id == 1) ? 3.0 : -1.0;
    float y = (id == 2) ? 3.0 : -1.0;
    gl_Position = vec4(x, y, 0.0, 1.0);
}
`;

export const FRAGMENT_SHADER = `#version 300 es
precision mediump float;
precision highp int;
uniform sampler2D u_tex;
uniform int u_height;
uniform float u_alpha_floor;
out vec4 out_color;
void main() {
    ivec2 coord = ivec2(int(gl_FragCoord.x), u_height - 1 - int(gl_FragCoord.y));
    vec4 c = texelFetch(u_tex, coord, 0);
    out_color = vec4(c.b, c.g, c.r, max(c.a, u_alpha_floor));
}
`;

const GECKO_UA_RE = /\b(?:firefox|gecko)\//i;
const LIKE_GECKO_RE = /\blike\s+gecko\b/gi;

function readGlFlag() {
    try {
        return globalThis.RUNE_CPU_GL;
    } catch {
        return undefined;
    }
}

function readUserAgent() {
    try {
        const ua = globalThis.navigator?.userAgent;
        return typeof ua === 'string' ? ua : '';
    } catch {
        return '';
    }
}

// Whether `CpuCanvas::under` should promote to the WebGL2 `texSubImage2D` uploader.
// Honors `globalThis.RUNE_CPU_GL` overrides (`false`/`'off'`/`'0'` force 2D; `true`/`'on'`/`'1'`
// force WebGL2). Otherwise skips Gecko/Firefox — where large-rect WebGL2 uploads on ANGLE D3D11
// regressed 2.4-2.8x and added ~146 MB PrivateBytes over the SIMD 2D path — while keeping Chromium
// and WebKit (including `like Gecko` tokens and iOS `FxiOS`) on WebGL2.
export function allowWebgl2(userAgent = readUserAgent(), flag = readGlFlag()) {
    if (flag === false || flag === 'off' || flag === '0') return false;
    if (flag === true || flag === 'on' || flag === '1') return true;
    if (typeof userAgent !== 'string' || userAgent.length === 0) return true;
    return !GECKO_UA_RE.test(userAgent.replace(LIKE_GECKO_RE, ''));
}

function drainGlError(gl) {
    if (!gl || typeof gl.getError !== 'function') return 0;
    const noErr = gl.NO_ERROR ?? 0;
    let first = noErr;
    for (let k = 0; k < 16; k++) {
        const e = gl.getError();
        if (e === noErr) break;
        if (first === noErr) first = e;
    }
    return first;
}

function releaseContext(gl) {
    try {
        const ext = typeof gl.getExtension === 'function' ? gl.getExtension('WEBGL_lose_context') : null;
        if (ext && typeof ext.loseContext === 'function') ext.loseContext();
    } catch {}
}

function compileShader(gl, type, source) {
    const shader = gl.createShader(type);
    if (!shader) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
        gl.deleteShader(shader);
        return null;
    }
    return shader;
}

export function createGlUploader(canvas, transparent, onLostCallback = null, userAgent = readUserAgent()) {
    if (!allowWebgl2(userAgent)) return null;
    if (!canvas || typeof canvas.getContext !== 'function') return null;
    const isTransparent = !!transparent;
    let gl = null;
    try {
        gl = canvas.getContext('webgl2', {
            alpha: isTransparent,
            antialias: false,
            depth: false,
            stencil: false,
            preserveDrawingBuffer: false,
            premultipliedAlpha: true,
            powerPreference: 'low-power',
        });
    } catch {
        return null;
    }
    if (!gl || (typeof gl.isContextLost === 'function' && gl.isContextLost())) {
        return null;
    }

    let vs = null;
    let fs = null;
    let program = null;
    let vao = null;
    try {
        vs = compileShader(gl, gl.VERTEX_SHADER, VERTEX_SHADER);
        if (!vs) {
            releaseContext(gl);
            return null;
        }
        fs = compileShader(gl, gl.FRAGMENT_SHADER, FRAGMENT_SHADER);
        if (!fs) {
            gl.deleteShader(vs);
            releaseContext(gl);
            return null;
        }
        program = gl.createProgram();
        if (!program) {
            gl.deleteShader(vs);
            gl.deleteShader(fs);
            releaseContext(gl);
            return null;
        }
        gl.attachShader(program, vs);
        gl.attachShader(program, fs);
        gl.linkProgram(program);
        gl.deleteShader(vs);
        gl.deleteShader(fs);
        vs = null;
        fs = null;
        if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
            gl.deleteProgram(program);
            releaseContext(gl);
            return null;
        }
        vao = gl.createVertexArray();
        if (!vao) {
            gl.deleteProgram(program);
            releaseContext(gl);
            return null;
        }
        const uTex = gl.getUniformLocation(program, 'u_tex');
        const uHeight = gl.getUniformLocation(program, 'u_height');
        const uAlphaFloor = gl.getUniformLocation(program, 'u_alpha_floor');
        if (uTex === null || uHeight === null || uAlphaFloor === null) {
            gl.deleteVertexArray(vao);
            gl.deleteProgram(program);
            releaseContext(gl);
            return null;
        }
        gl.useProgram(program);
        gl.bindVertexArray(vao);
        gl.activeTexture(gl.TEXTURE0);
        gl.uniform1i(uTex, 0);
        gl.uniform1f(uAlphaFloor, isTransparent ? 0.0 : 1.0);
        const maxTex = typeof gl.getParameter === 'function' ? Number(gl.getParameter(gl.MAX_TEXTURE_SIZE)) || 0 : 0;

        const state = {
            gl,
            canvas,
            program,
            vao,
            uHeight,
            maxTex,
            tex: null,
            texW: 0,
            texH: 0,
            lost: false,
            scratch: null,
            onLost: null,
        };
        const onLost = (ev) => {
            if (ev && typeof ev.preventDefault === 'function') ev.preventDefault();
            const wasLost = state.lost;
            state.lost = true;
            if (!wasLost && typeof onLostCallback === 'function') {
                try { onLostCallback(); } catch {}
            }
        };
        state.onLost = onLost;
        if (typeof canvas.addEventListener === 'function') {
            canvas.addEventListener('webglcontextlost', onLost, false);
        }
        return state;
    } catch {
        try {
            if (vs) gl.deleteShader(vs);
            if (fs) gl.deleteShader(fs);
            if (vao) gl.deleteVertexArray(vao);
            if (program) gl.deleteProgram(program);
        } catch {}
        releaseContext(gl);
        return null;
    }
}

export function isGlLost(state) {
    if (!state || !state.gl || state.lost) return true;
    if (typeof state.gl.isContextLost === 'function' && state.gl.isContextLost()) {
        state.lost = true;
        return true;
    }
    return false;
}

export function uploadGlRects(state, bgraBytes, width, height, rects, fullUpload) {
    if (isGlLost(state)) return false;
    const gl = state.gl;
    if (!(width > 0 && height > 0)) return true;
    if (!bgraBytes) return false;
    const rowBytes = width * 4;
    const fullBytes = rowBytes * height;
    if (bgraBytes.byteLength < fullBytes) return false;

    const needAlloc = !state.tex || state.texW !== width || state.texH !== height;
    const mustFull = !!fullUpload || needAlloc;
    if (!mustFull && (!rects || rects.length < 4)) return true;

    try {
        if (needAlloc) {
            if (state.scratch && state.scratch.byteLength > fullBytes) {
                state.scratch = null;
            }
            if (state.maxTex > 0 && (width > state.maxTex || height > state.maxTex)) {
                return false;
            }
            if (state.tex) gl.deleteTexture(state.tex);
            const tex = gl.createTexture();
            if (!tex) {
                state.tex = null;
                state.texW = 0;
                state.texH = 0;
                return false;
            }
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
            gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
            drainGlError(gl);
            gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, width, height);
            const allocErr = drainGlError(gl);
            const allocLost = typeof gl.isContextLost === 'function' && gl.isContextLost();
            if (allocErr !== (gl.NO_ERROR ?? 0) || allocLost) {
                if (allocLost) state.lost = true;
                try { gl.deleteTexture(tex); } catch {}
                state.tex = null;
                state.texW = 0;
                state.texH = 0;
                return false;
            }
            state.tex = tex;
            state.texW = width;
            state.texH = height;
            gl.viewport(0, 0, width, height);
            gl.uniform1i(state.uHeight, height);
        }

        const isShared = typeof SharedArrayBuffer !== 'undefined' && bgraBytes.buffer instanceof SharedArrayBuffer;
        const sliceSource = (start, end) => {
            const view = bgraBytes.subarray(start, end);
            if (!isShared) return view;
            const len = end - start;
            if (!state.scratch || state.scratch.byteLength < len) {
                state.scratch = new Uint8Array(len);
            }
            const dst = state.scratch.byteLength === len ? state.scratch : state.scratch.subarray(0, len);
            dst.set(view);
            return dst;
        };

        gl.pixelStorei(gl.UNPACK_ALIGNMENT, 4);
        gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);
        gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
        gl.pixelStorei(gl.UNPACK_ROW_LENGTH, width);
        gl.pixelStorei(gl.UNPACK_SKIP_ROWS, 0);

        let uploaded = false;
        try {
            if (mustFull) {
                gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, 0);
                gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, sliceSource(0, fullBytes));
                uploaded = true;
            } else {
                const count = rects.length & ~3;
                for (let i = 0; i < count; i += 4) {
                    const x0 = rects[i] >>> 0;
                    const y0 = rects[i + 1] >>> 0;
                    const rw = rects[i + 2] >>> 0;
                    const rh = rects[i + 3] >>> 0;
                    if (!(rw > 0 && rh > 0) || x0 + rw > width || y0 + rh > height) continue;
                    gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, x0);
                    const start = y0 * rowBytes;
                    const end = (y0 + rh) * rowBytes;
                    gl.texSubImage2D(gl.TEXTURE_2D, 0, x0, y0, rw, rh, gl.RGBA, gl.UNSIGNED_BYTE, sliceSource(start, end));
                    uploaded = true;
                }
            }
        } finally {
            gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 0);
            gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, 0);
        }

        if (needAlloc) {
            const upErr = drainGlError(gl);
            const upLost = typeof gl.isContextLost === 'function' && gl.isContextLost();
            if (upErr !== (gl.NO_ERROR ?? 0) || upLost) {
                if (upLost) state.lost = true;
                return false;
            }
        }
        if (uploaded) {
            gl.drawArrays(gl.TRIANGLES, 0, 3);
        }
        return true;
    } catch {
        if (typeof gl.isContextLost === 'function' && gl.isContextLost()) {
            state.lost = true;
        }
        return false;
    }
}

export function disposeGlUploader(state, canvas) {
    if (!state) return;
    const target = canvas || state.canvas;
    if (target && state.onLost && typeof target.removeEventListener === 'function') {
        try { target.removeEventListener('webglcontextlost', state.onLost, false); } catch {}
    }
    state.onLost = null;
    const gl = state.gl;
    state.gl = null;
    state.canvas = null;
    state.scratch = null;
    if (gl) {
        try {
            if (state.tex) gl.deleteTexture(state.tex);
            if (state.vao) gl.deleteVertexArray(state.vao);
            if (state.program) gl.deleteProgram(state.program);
        } catch {}
        const alreadyLost = state.lost || (typeof gl.isContextLost === 'function' && gl.isContextLost());
        if (!alreadyLost) {
            releaseContext(gl);
        }
    }
    state.tex = null;
    state.vao = null;
    state.program = null;
    state.texW = 0;
    state.texH = 0;
    state.lost = true;
}
