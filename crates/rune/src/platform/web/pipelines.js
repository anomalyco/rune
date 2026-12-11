// The renderer's pipelines compiled off the browser's GPU thread before the renderer is made.
// Pass 1 (`divert` / `settle`): while diverted, `device.createRenderPipeline` starts
// `createRenderPipelineAsync` with the same descriptor and answers immediately with a tiny
// stand-in while recording the `GPUBindGroupLayout`s, `GPUPipelineLayout`s, and `GPUShaderModule`s
// created for it.
// Pass 2 (`beginReplay` / `endReplay`): once every async pipeline resolves, a second cached
// `Renderer::try_new` receives the exact `GPUShaderModule`s, layouts, and async-compiled
// `GPURenderPipeline`s from Pass 1, installing them directly into `DevicePipelineCache` so the real
// renderer (and any shared-device islands) hit `DevicePipelineCache` with zero duplicate WGSL->MSL
// compilation on Safari/WebKit and zero GPU-thread stall on Dawn/wgpu.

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

function restoreDevice(device) {
    if (!device) return;
    delete device.createRenderPipeline;
    delete device.createShaderModule;
    delete device.createBindGroupLayout;
    delete device.createPipelineLayout;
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
// replay into `DevicePipelineCache`); `settle` ends the diversion.
export function divert(device) {
    const proto = GPUDevice.prototype;
    const started = [];
    const entries = [];
    const modules = new Map();
    const bgls = new Map();
    const layouts = new Map();
    let standIn = null;

    if (typeof proto.createBindGroupLayout === 'function') {
        device.createBindGroupLayout = (descriptor) => {
            const bgl = proto.createBindGroupLayout.call(device, descriptor);
            const key = bglKeyOf(descriptor);
            if (key !== null && bgl && typeof bgl === 'object') {
                bglKeys.set(bgl, key);
                bgls.set(key, bgl);
            }
            return bgl;
        };
    }
    if (typeof proto.createPipelineLayout === 'function') {
        device.createPipelineLayout = (descriptor) => {
            const layout = proto.createPipelineLayout.call(device, descriptor);
            const key = layoutDescriptorKey(descriptor);
            if (key !== null && layout && typeof layout === 'object') {
                layoutKeys.set(layout, key);
                layouts.set(key, layout);
            }
            return layout;
        };
    }
    if (typeof proto.createShaderModule === 'function') {
        device.createShaderModule = (descriptor) => {
            const mod = proto.createShaderModule.call(device, descriptor);
            if (typeof descriptor?.code === 'string' && mod && typeof mod === 'object') {
                shaderCodes.set(mod, descriptor.code);
                modules.set(descriptor.code, mod);
            }
            return mod;
        };
    }
    device.createRenderPipeline = (descriptor) => {
        entries.push(pipelineKeyOf(descriptor));
        started.push(device.createRenderPipelineAsync(descriptor).catch(() => null));
        standIn ??= proto.createRenderPipeline.call(device, standInDescriptor(device));
        return standIn;
    };
    return { device, started, entries, modules, bgls, layouts };
}

// Ends the diversion synchronously and resolves to the async-compiled pipelines once all finish.
export function settle(diverted) {
    restoreDevice(diverted?.device);
    return Promise.all(diverted.started);
}

// Installs temporary replay hooks on `diverted.device` so a follow-up `Renderer::try_new`
// populates `DevicePipelineCache` with the exact `GPUShaderModule`s, layouts, and async-compiled
// `GPURenderPipeline`s produced by `divert`/`settle`. Returns `false` (leaving `device` untouched)
// when no pipelines were recorded or any async compilation failed (`null`), so the real renderer
// runs validated creation and surfaces any browser error scope cleanly.
export function beginReplay(diverted, pipelines) {
    const device = diverted?.device;
    if (!device || !Array.isArray(pipelines) || pipelines.length === 0) return false;
    if (pipelines.length !== diverted.entries.length) return false;
    for (let i = 0; i < pipelines.length; i++) {
        if (!pipelines[i] || !diverted.entries[i]) return false;
    }

    const proto = GPUDevice.prototype;
    if (typeof proto.createBindGroupLayout === 'function') {
        device.createBindGroupLayout = (descriptor) => {
            const key = bglKeyOf(descriptor);
            if (key !== null && diverted.bgls.has(key)) {
                return diverted.bgls.get(key);
            }
            const bgl = proto.createBindGroupLayout.call(device, descriptor);
            if (key !== null && bgl && typeof bgl === 'object') {
                bglKeys.set(bgl, key);
            }
            return bgl;
        };
    }
    if (typeof proto.createPipelineLayout === 'function') {
        device.createPipelineLayout = (descriptor) => {
            const key = layoutDescriptorKey(descriptor);
            if (key !== null && diverted.layouts.has(key)) {
                return diverted.layouts.get(key);
            }
            const layout = proto.createPipelineLayout.call(device, descriptor);
            if (key !== null && layout && typeof layout === 'object') {
                layoutKeys.set(layout, key);
            }
            return layout;
        };
    }
    if (typeof proto.createShaderModule === 'function') {
        device.createShaderModule = (descriptor) => {
            if (typeof descriptor?.code === 'string' && diverted.modules.has(descriptor.code)) {
                return diverted.modules.get(descriptor.code);
            }
            const mod = proto.createShaderModule.call(device, descriptor);
            if (typeof descriptor?.code === 'string' && mod && typeof mod === 'object') {
                shaderCodes.set(mod, descriptor.code);
            }
            return mod;
        };
    }
    device.createRenderPipeline = (descriptor) => {
        const key = pipelineKeyOf(descriptor);
        if (key !== null) {
            for (let i = 0; i < diverted.entries.length; i++) {
                if (keysEqual(diverted.entries[i], key)) {
                    return pipelines[i];
                }
            }
        }
        return proto.createRenderPipeline.call(device, descriptor);
    };
    return true;
}

// Removes all temporary replay (or diversion) own-property hooks from `diverted.device`.
export function endReplay(diverted) {
    restoreDevice(diverted?.device);
}

function standInDescriptor(device) {
    const module = GPUDevice.prototype.createShaderModule.call(device, {
        code: '@vertex fn v() -> @builtin(position) vec4f { return vec4f(); } @fragment fn f() -> @location(0) vec4f { return vec4f(); }',
    });
    return { layout: 'auto', vertex: { module, entryPoint: 'v' }, fragment: { module, entryPoint: 'f', targets: [{ format: 'rgba8unorm' }] } };
}
