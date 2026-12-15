// The renderer's pipelines compiled off the browser's GPU thread before the renderer is made.
// Pass 1 (`divert` / `settle`): while diverted, `device.createRenderPipeline` starts
// `createRenderPipelineAsync` with the same descriptor and answers immediately with a tiny
// stand-in while recording the `GPUBindGroupLayout`s, `GPUPipelineLayout`s, and `GPUShaderModule`s
// created for it.
// Pass 2 (`beginReplay` / `endReplay`): once every async pipeline resolves, the Pass-2
// `Renderer::try_new` receives the exact `GPUShaderModule`s, layouts, and async-compiled
// `GPURenderPipeline`s from Pass 1, populating `DevicePipelineCache` (for shared-device islands
// and format switches) and returning that live `Renderer` directly into `ReadyGpu` so `gpu_side`
// skips a 3rd `Renderer::try_new` with zero duplicate WGSL->MSL compilation on Safari/WebKit and
// zero GPU-thread stall on Dawn/wgpu. Any replay miss sets `replayMissed` and returns the stand-in
// without invoking synchronous `createRenderPipeline`, so `pipelines::warm` evicts/aborts rather
// than caching or returning an unvalidated pipeline.

const HOOKED_METHODS = [
    'createBindGroupLayout',
    'createPipelineLayout',
    'createShaderModule',
    'createRenderPipeline',
];

const shaderCodes = new WeakMap();
const bglKeys = new WeakMap();
const layoutKeys = new WeakMap();

function safeJson(value) {
    try {
        return JSON.stringify(value);
    } catch {
        return null;
    }
}

function bglKeyOf(descriptor) {
    return safeJson(descriptor ?? null);
}

function layoutDescriptorKey(descriptor) {
    if (!descriptor) return 'auto';
    if (typeof descriptor === 'string') return descriptor;
    const groups = descriptor.bindGroupLayouts;
    if (!Array.isArray(groups)) return null;
    const mapped = [];
    for (let i = 0; i < groups.length; i++) {
        const g = groups[i];
        if (g == null) {
            mapped.push('null');
        } else {
            const k = bglKeys.get(g);
            if (k === undefined) return null;
            mapped.push(k);
        }
    }
    return `${descriptor.label ?? ''}|[${mapped.join(',')}]`;
}

function layoutKeyOf(layout) {
    if (layout == null || layout === 'auto') return 'auto';
    const k = layoutKeys.get(layout);
    return k === undefined ? null : k;
}

function moduleCodeOf(mod) {
    if (mod == null) return '';
    const code = shaderCodes.get(mod);
    return code === undefined ? null : code;
}

function pipelineSignature(descriptor) {
    const v = descriptor?.vertex;
    const f = descriptor?.fragment;
    return safeJson({
        label: descriptor?.label ?? null,
        vEntry: v?.entryPoint ?? null,
        vConstants: v?.constants ?? null,
        vBuffers: v?.buffers ?? null,
        fEntry: f?.entryPoint ?? null,
        fConstants: f?.constants ?? null,
        fTargets: f?.targets ?? null,
        primitive: descriptor?.primitive ?? null,
        multisample: descriptor?.multisample ?? null,
        depthStencil: descriptor?.depthStencil ?? null,
    });
}

function pipelineKeyOf(descriptor) {
    const sig = pipelineSignature(descriptor);
    const layoutKey = layoutKeyOf(descriptor?.layout);
    const vCode = moduleCodeOf(descriptor?.vertex?.module);
    const fCode = moduleCodeOf(descriptor?.fragment?.module);
    if (sig === null || layoutKey === null || vCode === null || fCode === null) {
        return null;
    }
    return { sig, layoutKey, vCode, fCode };
}

function keysEqual(a, b) {
    return a !== null
        && b !== null
        && a.sig === b.sig
        && a.layoutKey === b.layoutKey
        && a.vCode === b.vCode
        && a.fCode === b.fCode;
}

function saveOwnDescriptors(device) {
    const saved = new Map();
    if (!device) return saved;
    for (const name of HOOKED_METHODS) {
        saved.set(name, Object.getOwnPropertyDescriptor(device, name));
    }
    return saved;
}

function restoreDevice(device, saved) {
    if (!device) return;
    if (!saved) {
        for (const name of HOOKED_METHODS) {
            delete device[name];
        }
        return;
    }
    for (const [name, desc] of saved) {
        if (desc === undefined) {
            delete device[name];
        } else {
            Object.defineProperty(device, name, desc);
        }
    }
}

// Whether this browser's WebGPU can be probed early after the first CPU frame because it
// advertises `navigator.gpu.requestAdapter` and `createRenderPipelineAsync`. Only governs the
// async WebGPU probe: if `requestAdapter` later returns no adapter, the Rust startup machine
// still waits for a quiet window before starting synchronous WebGL2 setup.
export function compilesAsync() {
    return typeof globalThis.navigator?.gpu?.requestAdapter === 'function'
        && typeof globalThis.GPUDevice?.prototype?.createRenderPipelineAsync === 'function';
}

// Whether `device` compiles pipelines asynchronously.
export function canDivert(device) {
    return typeof device?.createRenderPipelineAsync === 'function';
}

// Starts diverting `device`'s createRenderPipeline (and recording shader modules and layouts for
// replay into `DevicePipelineCache`); `settle` ends the diversion and restores original descriptors.
export function divert(device) {
    const saved = saveOwnDescriptors(device);
    const proto = globalThis.GPUDevice?.prototype;
    const origBgl = typeof device?.createBindGroupLayout === 'function'
        ? device.createBindGroupLayout
        : proto?.createBindGroupLayout;
    const origLayout = typeof device?.createPipelineLayout === 'function'
        ? device.createPipelineLayout
        : proto?.createPipelineLayout;
    const origShader = typeof device?.createShaderModule === 'function'
        ? device.createShaderModule
        : proto?.createShaderModule;
    const origPipe = typeof device?.createRenderPipeline === 'function'
        ? device.createRenderPipeline
        : proto?.createRenderPipeline;

    const state = {
        device,
        saved,
        replaySaved: null,
        origBgl,
        origLayout,
        origShader,
        origPipe,
        standIn: null,
        started: [],
        entries: [],
        groupScopes: [],
        modules: new Map(),
        bgls: new Map(),
        layouts: new Map(),
        replayMissed: false,
    };

    if (typeof origBgl === 'function') {
        device.createBindGroupLayout = (descriptor) => {
            const key = bglKeyOf(descriptor);
            if (key !== null && state.bgls.has(key)) {
                return state.bgls.get(key);
            }
            const bgl = origBgl.call(device, descriptor);
            if (key !== null && bgl && typeof bgl === 'object') {
                bglKeys.set(bgl, key);
                state.bgls.set(key, bgl);
            }
            return bgl;
        };
    }
    if (typeof origLayout === 'function') {
        device.createPipelineLayout = (descriptor) => {
            const key = layoutDescriptorKey(descriptor);
            if (key !== null && state.layouts.has(key)) {
                return state.layouts.get(key);
            }
            const layout = origLayout.call(device, descriptor);
            if (key !== null && layout && typeof layout === 'object') {
                layoutKeys.set(layout, key);
                state.layouts.set(key, layout);
            }
            return layout;
        };
    }
    if (typeof origShader === 'function') {
        device.createShaderModule = (descriptor) => {
            if (typeof descriptor?.code === 'string' && state.modules.has(descriptor.code)) {
                return state.modules.get(descriptor.code);
            }
            const mod = origShader.call(device, descriptor);
            if (typeof descriptor?.code === 'string' && mod && typeof mod === 'object') {
                shaderCodes.set(mod, descriptor.code);
                state.modules.set(descriptor.code, mod);
            }
            return mod;
        };
    }
    device.createRenderPipeline = (descriptor) => {
        state.entries.push(pipelineKeyOf(descriptor));
        state.started.push(device.createRenderPipelineAsync(descriptor).catch(() => null));
        state.standIn ??= origPipe.call(device, standInDescriptor(device, origShader));
        return state.standIn;
    };
    return state;
}

// Pushes validation, out-of-memory, and internal WebGPU error scopes around an optional pre-warm
// group's shader-module and layout creation so errors in optional pipelines stay isolated from the
// core uber pipeline and never surface as uncaptured errors on `device`.
export function pushGroupScope(device) {
    if (typeof device?.pushErrorScope !== 'function' || typeof device?.popErrorScope !== 'function') {
        return false;
    }
    device.pushErrorScope('validation');
    device.pushErrorScope('out-of-memory');
    device.pushErrorScope('internal');
    return true;
}

// Pops the three WebGPU error scopes pushed by `pushGroupScope`, records the settled scope verdict
// on `diverted`, and returns its index (or `-1` if `pushed` is false).
export function popGroupScope(diverted, pushed) {
    if (!diverted || !pushed) return -1;
    const device = diverted.device;
    if (typeof device?.popErrorScope !== 'function') return -1;
    const caught = [
        device.popErrorScope().catch((e) => e ?? new Error('popErrorScope failed')),
        device.popErrorScope().catch((e) => e ?? new Error('popErrorScope failed')),
        device.popErrorScope().catch((e) => e ?? new Error('popErrorScope failed')),
    ];
    const ok = Promise.all(caught).then((errors) => !errors.some(Boolean));
    const index = diverted.groupScopes.length;
    diverted.groupScopes.push(ok);
    return index;
}

// Resolves to an array of booleans indicating whether each recorded optional group's WebGPU error
// scopes completed with zero errors.
export function settleGroupScopes(diverted) {
    return Promise.all(Array.isArray(diverted?.groupScopes) ? diverted.groupScopes : []);
}

// Whether optional group scope `index` (from `popGroupScope`) completed without errors.
export function groupScopeOk(scopes, index) {
    if (index < 0) return true;
    return Array.isArray(scopes) && index < scopes.length && Boolean(scopes[index]);
}

// Ends the diversion synchronously (restoring original own property descriptors) and resolves to
// the async-compiled pipelines once all finish.
export function settle(diverted) {
    if (diverted) {
        restoreDevice(diverted.device, diverted.saved);
        diverted.saved = null;
    }
    return Promise.all(diverted.started);
}

// Installs temporary replay hooks on `diverted.device` so a follow-up `Renderer::try_new`
// populates `DevicePipelineCache` with the exact `GPUShaderModule`s, layouts, and async-compiled
// `GPURenderPipeline`s produced by `divert`/`settle`. Returns `false` (leaving `device` untouched)
// when no pipelines were recorded or any async compilation failed (`null`), so the real renderer
// runs validated creation and surfaces any browser error scope cleanly.
//
// If an unexpected descriptor misses during replay, `createRenderPipeline` NEVER invokes an
// unchecked synchronous compile; instead it sets `diverted.replayMissed = true` and returns the
// stand-in so `pipelines::warm` discards/evicts instead of caching an unvalidated pipeline.
// Number of `createRenderPipeline` descriptors recorded so far during Pass 1 diversion.
export function entriesCount(diverted) {
    return Array.isArray(diverted?.entries) ? diverted.entries.length : 0;
}

// Whether every async-compiled pipeline in `[start, end)` succeeded (non-null pipeline and valid
// recorded descriptor key). An empty range (`start === end`) is trivially ready.
export function rangeReady(diverted, pipelines, start, end) {
    if (!diverted || !Array.isArray(pipelines) || pipelines.length !== diverted.entries.length) {
        return false;
    }
    if (start < 0 || end < start || end > pipelines.length) {
        return false;
    }
    for (let i = start; i < end; i++) {
        if (!pipelines[i] || !diverted.entries[i]) return false;
    }
    return true;
}

// Settles only the async pipelines in `[start, end)` together with optional error-scope index
// `scopeIndex` (from `popGroupScope`), resolving to the slice of compiled pipelines as soon as
// this group finishes (independent of slower sibling groups) or `null` if the group's error scope
// failed or any pipeline in `[start, end)` failed.
export function settleRange(diverted, start, end, scopeIndex = -1) {
    if (!diverted || !Array.isArray(diverted.started) || !Array.isArray(diverted.entries)) {
        return Promise.resolve(null);
    }
    if (diverted.started.length !== diverted.entries.length) {
        return Promise.resolve(null);
    }
    if (typeof start !== 'number' || typeof end !== 'number' || start < 0 || end < start || end > diverted.started.length) {
        return Promise.resolve(null);
    }
    if (scopeIndex >= 0 && (!Array.isArray(diverted.groupScopes) || scopeIndex >= diverted.groupScopes.length)) {
        return Promise.resolve(null);
    }
    const rangePromises = diverted.started.slice(start, end);
    const scopePromise = scopeIndex >= 0 ? diverted.groupScopes[scopeIndex] : Promise.resolve(true);
    return Promise.all([Promise.all(rangePromises), scopePromise]).then(([pipelines, scopeOk]) => {
        if (!scopeOk) return null;
        for (let i = 0; i < pipelines.length; i++) {
            if (!pipelines[i] || !diverted.entries[start + i]) return null;
        }
        return pipelines;
    });
}

function installReplayHooks(diverted, lookupPipeline) {
    const device = diverted.device;
    diverted.replayMissed = false;
    diverted.replaySaved = saveOwnDescriptors(device);
    const { origBgl, origLayout, origShader, origPipe } = diverted;

    if (typeof origBgl === 'function') {
        device.createBindGroupLayout = (descriptor) => {
            const key = bglKeyOf(descriptor);
            if (key !== null && diverted.bgls.has(key)) {
                return diverted.bgls.get(key);
            }
            const bgl = origBgl.call(device, descriptor);
            if (key !== null && bgl && typeof bgl === 'object') {
                bglKeys.set(bgl, key);
            }
            return bgl;
        };
    }
    if (typeof origLayout === 'function') {
        device.createPipelineLayout = (descriptor) => {
            const key = layoutDescriptorKey(descriptor);
            if (key !== null && diverted.layouts.has(key)) {
                return diverted.layouts.get(key);
            }
            const layout = origLayout.call(device, descriptor);
            if (key !== null && layout && typeof layout === 'object') {
                layoutKeys.set(layout, key);
            }
            return layout;
        };
    }
    if (typeof origShader === 'function') {
        device.createShaderModule = (descriptor) => {
            if (typeof descriptor?.code === 'string' && diverted.modules.has(descriptor.code)) {
                return diverted.modules.get(descriptor.code);
            }
            const mod = origShader.call(device, descriptor);
            if (typeof descriptor?.code === 'string' && mod && typeof mod === 'object') {
                shaderCodes.set(mod, descriptor.code);
            }
            return mod;
        };
    }
    device.createRenderPipeline = (descriptor) => {
        const key = pipelineKeyOf(descriptor);
        if (key !== null) {
            const hit = lookupPipeline(key);
            if (hit) return hit;
        }
        diverted.replayMissed = true;
        diverted.standIn ??= origPipe.call(device, standInDescriptor(device, origShader));
        return diverted.standIn;
    };
}

// Like `beginReplay`, but requires only the first `requiredCount` core pipelines (`[0, requiredCount)`)
// to have succeeded so an optional effect compilation failure never discards core async pipelines.
// Callers gate each optional replay group with `rangeReady(diverted, pipelines, start, end)`.
export function beginPartialReplay(diverted, pipelines, requiredCount) {
    const device = diverted?.device;
    if (!device || !Array.isArray(pipelines) || pipelines.length === 0) return false;
    if (pipelines.length !== diverted.entries.length) return false;
    if (typeof requiredCount !== 'number' || requiredCount <= 0 || requiredCount > pipelines.length) {
        return false;
    }
    if (!rangeReady(diverted, pipelines, 0, requiredCount)) return false;

    installReplayHooks(diverted, (key) => {
        for (let i = 0; i < diverted.entries.length; i++) {
            if (pipelines[i] && keysEqual(diverted.entries[i], key)) {
                return pipelines[i];
            }
        }
        return null;
    });
    return true;
}

// Installs temporary replay hooks for a single settled range `[start, end)` (from `settleRange`),
// returning `false` (leaving `device` untouched) if any pipeline in the range is missing.
// Pair with `pauseReplay(diverted)` so sibling groups can still settle and replay later, and call
// `endReplay(diverted)` once all groups have finished.
export function beginRangeReplay(diverted, pipelines, start, end) {
    const device = diverted?.device;
    if (!device || !Array.isArray(pipelines) || !Array.isArray(diverted.entries)) return false;
    if (typeof start !== 'number' || typeof end !== 'number' || start < 0 || end <= start || end > diverted.entries.length) {
        return false;
    }
    const count = end - start;
    if (pipelines.length !== count) return false;
    for (let i = 0; i < count; i++) {
        if (!pipelines[i] || !diverted.entries[start + i]) return false;
    }
    installReplayHooks(diverted, (key) => {
        for (let i = 0; i < count; i++) {
            if (pipelines[i] && keysEqual(diverted.entries[start + i], key)) {
                return pipelines[i];
            }
        }
        return null;
    });
    return true;
}

// Restores original own property descriptors saved by `beginRangeReplay` without clearing
// Pass-1 maps (`bgls`, `layouts`, `modules`, `entries`), so sibling ranges can still replay.
export function pauseReplay(diverted) {
    if (!diverted) return;
    if (diverted.replaySaved) {
        restoreDevice(diverted.device, diverted.replaySaved);
        diverted.replaySaved = null;
    }
}

export function beginReplay(diverted, pipelines) {
    if (!Array.isArray(pipelines) || pipelines.length === 0) return false;
    return beginPartialReplay(diverted, pipelines, pipelines.length);
}

// Whether any `createRenderPipeline` call during Pass 2 replay missed the async-compiled set.
export function replayMissed(diverted) {
    return Boolean(diverted?.replayMissed);
}

// Restores all original own property descriptors saved by `beginReplay` (or `divert`) and clears
// transient Pass-1 maps so only the returned live `Renderer` and `DevicePipelineCache` retain them.
export function endReplay(diverted) {
    if (!diverted) return;
    if (diverted.replaySaved) {
        restoreDevice(diverted.device, diverted.replaySaved);
        diverted.replaySaved = null;
    } else if (diverted.saved) {
        restoreDevice(diverted.device, diverted.saved);
        diverted.saved = null;
    }
    diverted.bgls?.clear();
    diverted.layouts?.clear();
    diverted.modules?.clear();
    if (Array.isArray(diverted.entries)) diverted.entries.length = 0;
    if (Array.isArray(diverted.started)) diverted.started.length = 0;
    if (Array.isArray(diverted.groupScopes)) diverted.groupScopes.length = 0;
    diverted.standIn = null;
}

function standInDescriptor(device, origShader) {
    const createShader = typeof origShader === 'function'
        ? origShader
        : globalThis.GPUDevice.prototype.createShaderModule;
    const module = createShader.call(device, {
        code: '@vertex fn v() -> @builtin(position) vec4f { return vec4f(); } @fragment fn f() -> @location(0) vec4f { return vec4f(); }',
    });
    return { layout: 'auto', vertex: { module, entryPoint: 'v' }, fragment: { module, entryPoint: 'f', targets: [{ format: 'rgba8unorm' }] } };
}
