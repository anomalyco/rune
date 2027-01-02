#!/usr/bin/env node
// Verifies end-to-end WebAssembly code-splitting output for `examples/web-split`.
// Exports pure `verifySplitBuild()` and `verifyDeterminism()` for unit tests and runs a 3-stage
// real-build CLI check (determinism + stripped ceilings, named symbol ownership, planted leak rejection).

import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { measureBrotliSize, parseWasm } from './wasm-size-report.mjs';
import {
    MAIN_IMPORT_MODULE,
    SHARED_IMPORT_MODULE,
    formatSyncLoadReport,
    parseSlotMap,
    readSlotFunctionNameFromBytes,
} from './web-chunk-loader.mjs';

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(SCRIPT_DIR, '..');
const WEB_BUILD = join(SCRIPT_DIR, 'web-build.sh');

export const DEFAULT_BUDGETS = Object.freeze({
    maxMainRawBytes: 4 * 1024 * 1024,
    maxMainBrotliBytes: 1200 * 1024,
});

const SPLIT_SUBMODULE_RE = /\bweb_split::(settings|dashboard|shared)::/;
const CALLER_STUB_RE = /\bweb_split::(?:settings::load_settings|dashboard::load_dashboard)\b/g;
const UNTAGGED_CHUNK_FILE_RE = /^[a-z0-9][a-z0-9_-]*\.[0-9a-f]{12}\.wasm$/;
const GENERIC_WRAPPER_NAME_RE = /^(?:_w[0-9A-Za-z]+|__rune_gen_\d+)(?:_[1-9]\d*)?$/;

function chunkFileMatches(file, expectedName, expectedChunkTag) {
    if (typeof file !== 'string') return false;
    if (expectedChunkTag) {
        const prefix = `${expectedName}.${expectedChunkTag}.`;
        return file.startsWith(prefix) && /^[0-9a-f]{12}\.wasm$/.test(file.slice(prefix.length));
    }
    return UNTAGGED_CHUNK_FILE_RE.test(file) && file.startsWith(`${expectedName}.`);
}

function sha256Hex(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

function hasCustomSection(parsed, name) {
    return parsed.sections.some((s) => s.customName === name);
}

/**
 * Returns true if `symbolName` only references the `#[rune::split]` caller-side async wrapper
 * (`web_split::settings::load_settings` or `web_split::dashboard::load_dashboard`) and no body
 * symbols from `settings`, `dashboard`, or `shared`.
 */
export function isSplitCallerStub(symbolName) {
    if (!SPLIT_SUBMODULE_RE.test(symbolName)) return false;
    const stripped = symbolName.replace(CALLER_STUB_RE, '');
    return !SPLIT_SUBMODULE_RE.test(stripped);
}

function ownedModuleMatches(parsed, modulePrefix, { allowStubs = false } = {}) {
    return parsed.functions
        .map((f) => f.name)
        .filter((name) => {
            if (!name.includes(modulePrefix)) return false;
            return !(allowStubs && isSplitCallerStub(name));
        });
}

function readArtifact(dir, relFile, label, errors) {
    if (typeof relFile !== 'string' || !relFile) {
        errors.push(`manifest ${label}.file is missing`);
        return null;
    }
    const full = join(dir, relFile);
    if (!existsSync(full)) {
        errors.push(`missing ${label} artifact on disk: ${relFile}`);
        return null;
    }
    const bytes = new Uint8Array(readFileSync(full));
    let parsed = null;
    try {
        parsed = parseWasm(bytes);
    } catch (err) {
        errors.push(`${label} (${relFile}) failed WASM parse: ${err.message}`);
        return null;
    }
    return { bytes, parsed, sha256: sha256Hex(bytes) };
}

/**
 * Verifies a single split build directory against manifest, stripping, chunking, budget, and
 * (when `expectNames` is true) exact Rust symbol-ownership invariants.
 */
function buildDummyMainImports(mainMod) {
    const imports = Object.create(null);
    for (const imp of WebAssembly.Module.imports(mainMod)) {
        const ns = imports[imp.module] ?? (imports[imp.module] = Object.create(null));
        if (imp.kind === 'function') {
            ns[imp.name] = () => {};
        } else if (imp.kind === 'tag') {
            ns[imp.name] = WebAssembly.JSTag ?? new WebAssembly.Tag({ parameters: ['externref'] });
        } else if (imp.kind === 'global') {
            ns[imp.name] = new WebAssembly.Global({ value: 'i32', mutable: false }, 0);
        } else if (imp.kind === 'memory') {
            ns[imp.name] = new WebAssembly.Memory({ initial: 1 });
        } else if (imp.kind === 'table') {
            ns[imp.name] = new WebAssembly.Table({ initial: 0, element: 'anyfunc' });
        }
    }
    return imports;
}

function verifyWasmLinkage(mainLabel, mainArt, sharedArt, sharedFile, chunkArts, requireGenericWrapper, errors) {
    let mainMod;
    try {
        mainMod = new WebAssembly.Module(mainArt.bytes);
    } catch (err) {
        errors.push(`${mainLabel} failed WebAssembly.Module compile: ${err.message}`);
        return;
    }

    const forbiddenImports = WebAssembly.Module.imports(mainMod).filter(
        (imp) => imp.module === '__wbindgen_placeholder__'
            || imp.module === '__wbindgen_externref_xform__'
            || imp.name.endsWith('_unused'),
    );
    if (forbiddenImports.length > 0) {
        const sample = forbiddenImports.slice(0, 6).map((i) => `${i.module}::${i.name}`).join(', ');
        errors.push(`${mainLabel} retained ${forbiddenImports.length} forbidden wasm-bindgen import(s): ${sample}`);
    }

    let mainInst;
    try {
        mainInst = new WebAssembly.Instance(mainMod, buildDummyMainImports(mainMod));
    } catch (err) {
        errors.push(`${mainLabel} failed WebAssembly.Instance link check: ${err.message}`);
        return;
    }

    const linkedModules = [];
    let sharedInst = null;
    if (sharedArt) {
        try {
            const sharedMod = new WebAssembly.Module(sharedArt.bytes);
            sharedInst = new WebAssembly.Instance(sharedMod, { [MAIN_IMPORT_MODULE]: mainInst.exports });
            linkedModules.push(sharedMod);
        } catch (err) {
            errors.push(`shared (${sharedFile}) failed WebAssembly.Instance link check: ${err.message}`);
        }
    }

    const chunkImports = { [MAIN_IMPORT_MODULE]: mainInst.exports };
    if (sharedInst) {
        chunkImports[SHARED_IMPORT_MODULE] = sharedInst.exports;
    }
    for (const { name, file, art } of chunkArts) {
        try {
            const chunkMod = new WebAssembly.Module(art.bytes);
            new WebAssembly.Instance(chunkMod, chunkImports);
            linkedModules.push(chunkMod);
        } catch (err) {
            errors.push(`chunk "${name}" (${file}) failed WebAssembly.Instance link check: ${err.message}`);
        }
    }

    if (requireGenericWrapper) {
        const mainGenExports = new Set(
            WebAssembly.Module.exports(mainMod)
                .filter((exp) => exp.kind === 'function' && GENERIC_WRAPPER_NAME_RE.test(exp.name))
                .map((exp) => exp.name),
        );
        const matched = new Set();
        for (const mod of linkedModules) {
            for (const imp of WebAssembly.Module.imports(mod)) {
                if (
                    imp.module === MAIN_IMPORT_MODULE
                    && imp.kind === 'function'
                    && GENERIC_WRAPPER_NAME_RE.test(imp.name)
                    && mainGenExports.has(imp.name)
                ) {
                    matched.add(imp.name);
                }
            }
        }
        if (matched.size === 0) {
            errors.push(
                `${mainLabel} matched 0 _w* / __rune_gen_* wrapper export/import pair(s) across shared/chunks (expected >= 1; main exported ${mainGenExports.size})`,
            );
        }
    }
}

export function verifySplitBuild(dir, options = {}) {
    const {
        expectNames = false,
        expectedChunks = ['dashboard', 'settings'],
        requireShared = true,
        requireLoader = false,
        requireUnstampedLoader = false,
        requireGenericWrapper = false,
        manifestFile = 'split-manifest.json',
        expectedMainFile = 'app_bg.wasm',
        expectedChunkTag = null,
        checkBudgets = !expectNames,
        maxMainRawBytes = DEFAULT_BUDGETS.maxMainRawBytes,
        maxMainBrotliBytes = DEFAULT_BUDGETS.maxMainBrotliBytes,
        measureBrotli = measureBrotliSize,
    } = options;

    const errors = [];
    const manifestPath = join(dir, manifestFile);
    if (!existsSync(manifestPath)) {
        return { ok: false, errors: [`missing ${manifestFile} in ${dir}`], manifest: null, summary: null };
    }

    let manifest;
    try {
        manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
    } catch (err) {
        return { ok: false, errors: [`invalid ${manifestFile}: ${err.message}`], manifest: null, summary: null };
    }

    if (typeof manifest.build_id !== 'string' || !/^[0-9a-f]{16}$/.test(manifest.build_id)) {
        errors.push(`invalid manifest.build_id: ${JSON.stringify(manifest.build_id)}`);
    }
    if (expectedChunkTag !== null) {
        if (manifest.chunk_tag !== expectedChunkTag) {
            errors.push(`expected manifest.chunk_tag === ${JSON.stringify(expectedChunkTag)}, got ${JSON.stringify(manifest.chunk_tag)}`);
        }
    } else if (manifest.chunk_tag !== undefined && manifest.chunk_tag !== null) {
        errors.push(`unexpected manifest.chunk_tag on untagged variant: ${JSON.stringify(manifest.chunk_tag)}`);
    }
    if (requireLoader) {
        const loaderPath = join(dir, 'chunk-loader.js');
        if (!existsSync(loaderPath)) {
            errors.push('missing chunk-loader.js in split build output');
        } else {
            const loaderSrc = readFileSync(loaderPath, 'utf8');
            const manifestDecl = loaderSrc.match(/const\s+SPLIT_MANIFEST\s*=\s*([^\n;]+)/);
            if (manifestDecl && manifestDecl[1].trim() !== 'null') {
                errors.push('chunk-loader.js must remain unstamped (const SPLIT_MANIFEST = null;)');
            } else if (requireUnstampedLoader && (!manifestDecl || manifestDecl[1].trim() !== 'null')) {
                errors.push('chunk-loader.js is missing unstamped `const SPLIT_MANIFEST = null;` declaration');
            }
        }
    }

    const mainMeta = manifest.main;
    if (!mainMeta || mainMeta.file !== expectedMainFile) {
        errors.push(`expected manifest.main.file === ${JSON.stringify(expectedMainFile)}, got ${JSON.stringify(mainMeta?.file)}`);
    }
    const mainArt = readArtifact(dir, mainMeta?.file ?? expectedMainFile, 'main', errors);
    let mainBrotliBytes = null;
    if (mainArt) {
        if (mainMeta?.sha256 && mainMeta.sha256 !== mainArt.sha256) {
            errors.push(`main sha256 mismatch: manifest=${mainMeta.sha256}, disk=${mainArt.sha256}`);
        }
        if (!hasCustomSection(mainArt.parsed, 'rune_build_id')) {
            errors.push(`${expectedMainFile} is missing rune_build_id custom section`);
        }
        if (expectNames && !mainArt.parsed.hasNameSection) {
            errors.push(`${expectedMainFile} is missing expected \`name\` custom section (--names build)`);
        }
        if (!expectNames && mainArt.parsed.hasNameSection) {
            errors.push(`${expectedMainFile} retained \`name\` custom section in stripped release build`);
        }
        if (typeof mainMeta?.raw_bytes === 'number' && mainMeta.raw_bytes !== mainArt.bytes.length) {
            errors.push(`main raw_bytes mismatch: manifest=${mainMeta.raw_bytes}, disk=${mainArt.bytes.length}`);
        }
        const brFilePath = join(dir, `${mainMeta?.file ?? expectedMainFile}.br`);
        mainBrotliBytes = existsSync(brFilePath)
            ? readFileSync(brFilePath).length
            : measureBrotli(mainArt.bytes);
        if (checkBudgets) {
            if (!Number.isFinite(maxMainRawBytes) || maxMainRawBytes <= 0) {
                errors.push(`invalid maxMainRawBytes ceiling: ${String(maxMainRawBytes)}`);
            } else if (!Number.isFinite(mainArt.bytes.length) || mainArt.bytes.length <= 0) {
                errors.push(`${expectedMainFile} raw size could not be measured (fail-closed budget check)`);
            } else if (mainArt.bytes.length > maxMainRawBytes) {
                errors.push(`${expectedMainFile} raw size ${mainArt.bytes.length} exceeds ceiling ${maxMainRawBytes}`);
            }
            if (!Number.isFinite(maxMainBrotliBytes) || maxMainBrotliBytes <= 0) {
                errors.push(`invalid maxMainBrotliBytes ceiling: ${String(maxMainBrotliBytes)}`);
            } else if (!Number.isFinite(mainBrotliBytes) || mainBrotliBytes <= 0) {
                errors.push(`${expectedMainFile} brotli size could not be measured (fail-closed budget check)`);
            } else if (mainBrotliBytes > maxMainBrotliBytes) {
                errors.push(`${expectedMainFile} brotli size ${mainBrotliBytes} exceeds ceiling ${maxMainBrotliBytes}`);
            }
        }
        if (expectNames) {
            const leaked = mainArt.parsed.functions
                .map((f) => f.name)
                .filter((name) => SPLIT_SUBMODULE_RE.test(name) && !isSplitCallerStub(name));
            if (leaked.length > 0) {
                errors.push(
                    `${expectedMainFile} leaked ${leaked.length} split-chunk symbol(s): ${leaked.slice(0, 6).join(', ')}`,
                );
            }
        }
    }

    let sharedArt = null;
    if (requireShared) {
        if (!manifest.shared || manifest.shared.name !== 'shared') {
            errors.push('manifest.shared is missing (expected auto-extracted shared chunk)');
        } else {
            if (!chunkFileMatches(manifest.shared.file, 'shared', expectedChunkTag)) {
                errors.push(`shared chunk filename is not content-addressed: ${manifest.shared.file}`);
            }
            sharedArt = readArtifact(dir, manifest.shared.file, 'shared', errors);
            if (sharedArt) {
                if (manifest.shared.sha256 && manifest.shared.sha256 !== sharedArt.sha256) {
                    errors.push(`shared sha256 mismatch: manifest=${manifest.shared.sha256}, disk=${sharedArt.sha256}`);
                }
                if (hasCustomSection(sharedArt.parsed, 'rune_build_id')) {
                    errors.push('shared chunk must not carry rune_build_id custom section');
                }
                if (expectNames && !sharedArt.parsed.hasNameSection) {
                    errors.push('shared chunk is missing expected `name` custom section');
                }
                if (!expectNames && sharedArt.parsed.hasNameSection) {
                    errors.push('shared chunk retained `name` custom section in stripped release build');
                }
                if (expectNames) {
                    const sharedSyms = ownedModuleMatches(sharedArt.parsed, 'web_split::shared::');
                    if (sharedSyms.length === 0) {
                        errors.push('shared chunk contains zero web_split::shared:: symbols');
                    }
                    for (const forbidden of ['web_split::settings::', 'web_split::dashboard::']) {
                        const bad = ownedModuleMatches(sharedArt.parsed, forbidden);
                        if (bad.length > 0) {
                            errors.push(`shared chunk contains forbidden ${forbidden} symbol(s): ${bad.slice(0, 4).join(', ')}`);
                        }
                    }
                }
            }
        }
    }

    const chunkArts = [];
    const chunkMap = new Map();
    for (const chunk of manifest.chunks ?? []) {
        chunkMap.set(chunk.name, chunk);
    }
    for (const name of expectedChunks) {
        const meta = chunkMap.get(name);
        if (!meta) {
            errors.push(`manifest.chunks is missing expected chunk "${name}"`);
            continue;
        }
        if (!chunkFileMatches(meta.file, name, expectedChunkTag)) {
            errors.push(`chunk "${name}" filename is not content-addressed: ${meta.file}`);
        }
        if (!Array.isArray(meta.split_points) || meta.split_points.length === 0) {
            errors.push(`chunk "${name}" has no recorded split_points`);
        }
        if (requireShared && (!Array.isArray(meta.imports) || !meta.imports.includes('shared'))) {
            errors.push(`chunk "${name}" does not declare "shared" in manifest imports: ${JSON.stringify(meta.imports)}`);
        }
        const art = readArtifact(dir, meta.file, `chunk:${name}`, errors);
        if (!art) continue;
        chunkArts.push({ name, file: meta.file, art });
        if (meta.sha256 && meta.sha256 !== art.sha256) {
            errors.push(`chunk "${name}" sha256 mismatch: manifest=${meta.sha256}, disk=${art.sha256}`);
        }
        if (hasCustomSection(art.parsed, 'rune_build_id')) {
            errors.push(`chunk "${name}" must not carry rune_build_id custom section`);
        }
        if (expectNames && !art.parsed.hasNameSection) {
            errors.push(`chunk "${name}" is missing expected \`name\` custom section`);
        }
        if (!expectNames && art.parsed.hasNameSection) {
            errors.push(`chunk "${name}" retained \`name\` custom section in stripped release build`);
        }
        if (expectNames) {
            const ownPrefix = `web_split::${name}::`;
            const ownSyms = ownedModuleMatches(art.parsed, ownPrefix);
            if (ownSyms.length === 0) {
                errors.push(`chunk "${name}" contains zero ${ownPrefix} symbols`);
            }
            const others = ['settings', 'dashboard', 'shared'].filter((m) => m !== name);
            for (const other of others) {
                const bad = ownedModuleMatches(art.parsed, `web_split::${other}::`);
                if (bad.length > 0) {
                    errors.push(
                        `chunk "${name}" contains forbidden web_split::${other}:: symbol(s): ${bad.slice(0, 4).join(', ')}`,
                    );
                }
            }
        }
    }

    if (mainArt) {
        verifyWasmLinkage(expectedMainFile, mainArt, sharedArt, manifest.shared?.file ?? null, chunkArts, requireGenericWrapper, errors);
    }

    return {
        ok: errors.length === 0,
        errors,
        manifest,
        summary: {
            buildId: manifest.build_id,
            mainRawBytes: mainArt?.bytes.length ?? null,
            mainBrotliBytes,
            sharedFile: manifest.shared?.file ?? null,
            chunks: (manifest.chunks ?? []).map((c) => ({ name: c.name, file: c.file, rawBytes: c.raw_bytes })),
        },
    };
}

/**
 * Verifies two independent `--split` build directories produced 100% byte-identical manifests,
 * build IDs, filenames, hashes, and `.wasm` binaries.
 */
/**
 * Verifies a `--split --dual-gpu` build directory containing both the slim WebGPU split build
 * (`app_bg.wasm` + `split-manifest.json`) and the tagged WebGL2 fallback split build
 * (`app-webgl_bg.wasm` + `split-manifest-webgl.json`), one unstamped `chunk-loader.js`,
 * `loader.js` with stamped split `BUILD_VERSIONS`, matching logical chunk sets, and non-colliding
 * chunk filenames across variants.
 */
export function verifyDualSplitBuild(dir, options = {}) {
    const errors = [];
    const webgpu = verifySplitBuild(dir, {
        ...options,
        manifestFile: 'split-manifest.json',
        expectedMainFile: 'app_bg.wasm',
        expectedChunkTag: null,
        requireLoader: true,
        requireUnstampedLoader: true,
    });
    for (const e of webgpu.errors) errors.push(`[webgpu] ${e}`);

    const webgl = verifySplitBuild(dir, {
        ...options,
        manifestFile: 'split-manifest-webgl.json',
        expectedMainFile: 'app-webgl_bg.wasm',
        expectedChunkTag: 'webgl',
        requireLoader: false,
    });
    for (const e of webgl.errors) errors.push(`[webgl] ${e}`);

    const loaderPath = join(dir, 'loader.js');
    if (!existsSync(loaderPath)) {
        errors.push('missing loader.js in dual-GPU split build output');
    } else {
        const loaderSrc = readFileSync(loaderPath, 'utf8');
        const match = loaderSrc.match(/const\s+BUILD_VERSIONS\s*=\s*(\{[\s\S]*?\});/);
        if (!match) {
            errors.push('loader.js is missing stamped BUILD_VERSIONS object');
        } else {
            try {
                const versions = JSON.parse(match[1]);
                if (!versions.chunkLoader || typeof versions.chunkLoader !== 'string') {
                    errors.push('loader.js BUILD_VERSIONS is missing chunkLoader hash');
                }
                if (!versions.webgpu?.manifest || typeof versions.webgpu.manifest !== 'string') {
                    errors.push('loader.js BUILD_VERSIONS.webgpu is missing manifest hash');
                }
                if (!versions.webgl?.manifest || typeof versions.webgl.manifest !== 'string') {
                    errors.push('loader.js BUILD_VERSIONS.webgl is missing manifest hash');
                }
            } catch (err) {
                errors.push(`loader.js BUILD_VERSIONS is not valid JSON: ${err.message}`);
            }
        }
    }

    if (webgpu.manifest && webgl.manifest) {
        const gpuNames = (webgpu.manifest.chunks ?? []).map((c) => c.name).sort();
        const glNames = (webgl.manifest.chunks ?? []).map((c) => c.name).sort();
        if (JSON.stringify(gpuNames) !== JSON.stringify(glNames)) {
            errors.push(
                `logical chunk sets differ across variants: webgpu=${JSON.stringify(gpuNames)} !== webgl=${JSON.stringify(glNames)}`,
            );
        }
        if (webgpu.manifest.build_id === webgl.manifest.build_id) {
            errors.push(`webgpu and webgl variants must have distinct build_id values (both ${webgpu.manifest.build_id})`);
        }
        const gpuFiles = new Set([
            webgpu.manifest.shared?.file,
            ...(webgpu.manifest.chunks ?? []).map((c) => c.file),
        ].filter(Boolean));
        const glFiles = [
            webgl.manifest.shared?.file,
            ...(webgl.manifest.chunks ?? []).map((c) => c.file),
        ].filter(Boolean);
        for (const f of glFiles) {
            if (gpuFiles.has(f)) {
                errors.push(`chunk filename collision between webgpu and webgl variants: ${f}`);
            }
        }
    }

    return { ok: errors.length === 0, errors, webgpu, webgl };
}

export function verifyDeterminism(dirA, dirB, options = {}) {
    const manifestFile = options.manifestFile ?? 'split-manifest.json';
    const errors = [];
    const manTextA = readFileSync(join(dirA, manifestFile), 'utf8');
    const manTextB = readFileSync(join(dirB, manifestFile), 'utf8');
    const manA = JSON.parse(manTextA);
    const manB = JSON.parse(manTextB);

    if (manA.build_id !== manB.build_id) {
        errors.push(`build_id drift across identical builds: ${manA.build_id} !== ${manB.build_id}`);
    }
    if (manTextA !== manTextB) {
        errors.push(`${manifestFile} bytes differ across identical builds`);
    }

    const filesA = [manA.main?.file, manA.shared?.file, ...(manA.chunks ?? []).map((c) => c.file)].filter(Boolean);
    const filesB = [manB.main?.file, manB.shared?.file, ...(manB.chunks ?? []).map((c) => c.file)].filter(Boolean);
    if (JSON.stringify(filesA) !== JSON.stringify(filesB)) {
        errors.push(`emitted wasm file lists differ: ${JSON.stringify(filesA)} !== ${JSON.stringify(filesB)}`);
        return { ok: false, errors };
    }

    for (const file of filesA) {
        const bytesA = readFileSync(join(dirA, file));
        const bytesB = readFileSync(join(dirB, file));
        if (!bytesA.equals(bytesB)) {
            errors.push(
                `wasm artifact "${file}" differs across identical builds (${sha256Hex(bytesA)} !== ${sha256Hex(bytesB)})`,
            );
        }
    }
    return { ok: errors.length === 0, errors };
}

/**
 * Verifies that every chunk expected to stay unchanged between two split build directories keeps
 * the exact same content-addressed filename, manifest hash, and on-disk `.wasm` bytes.
 */
export function verifyChunkStability(dirA, dirB, options = {}) {
    const manifestFile = options.manifestFile ?? 'split-manifest.json';
    const changedSet = new Set(options.changedChunks ?? []);
    const requireChanged = options.requireChanged ?? false;
    const errors = [];
    const manA = JSON.parse(readFileSync(join(dirA, manifestFile), 'utf8'));
    const manB = JSON.parse(readFileSync(join(dirB, manifestFile), 'utf8'));

    const indexChunks = (man) => {
        const map = new Map();
        if (man.shared?.name) map.set(man.shared.name, man.shared);
        for (const c of man.chunks ?? []) {
            if (c?.name) map.set(c.name, c);
        }
        return map;
    };
    const byNameA = indexChunks(manA);
    const byNameB = indexChunks(manB);
    const targets = Array.isArray(options.unchangedChunks)
        ? options.unchangedChunks
        : [...byNameA.keys()].filter((name) => !changedSet.has(name));

    for (const name of targets) {
        const a = byNameA.get(name);
        const b = byNameB.get(name);
        if (!a) {
            errors.push(`expected unchanged chunk "${name}" is missing from build A`);
            continue;
        }
        if (!b) {
            errors.push(`expected unchanged chunk "${name}" is missing from build B`);
            continue;
        }
        if (a.file !== b.file) {
            errors.push(`unchanged chunk "${name}" filename changed: ${a.file} !== ${b.file}`);
        }
        if (a.hash !== b.hash) {
            errors.push(`unchanged chunk "${name}" hash changed: ${a.hash} !== ${b.hash}`);
        }
        const pathA = join(dirA, a.file);
        const pathB = join(dirB, b.file);
        if (!existsSync(pathA) || !existsSync(pathB)) {
            errors.push(`unchanged chunk "${name}" artifact missing on disk (${a.file} / ${b.file})`);
            continue;
        }
        const bytesA = readFileSync(pathA);
        const bytesB = readFileSync(pathB);
        if (!bytesA.equals(bytesB)) {
            errors.push(
                `unchanged chunk "${name}" bytes changed (${sha256Hex(bytesA)} !== ${sha256Hex(bytesB)})`,
            );
        }
    }

    if (requireChanged) {
        for (const name of changedSet) {
            const a = byNameA.get(name);
            const b = byNameB.get(name);
            if (a && b && a.file === b.file && a.hash === b.hash) {
                errors.push(`expected changed chunk "${name}" kept identical file and hash (${a.file})`);
            }
        }
    }

    return { ok: errors.length === 0, errors, checked: targets };
}

/**
 * Verifies that a recorded `window.__runeSplitSyncLoads()` array contains at most `maxSyncLoads`
 * entries (default `0`). When `slotsFile`, `slotMap`, or `namesDir` is provided, fills in missing
 * `function` names for stripped builds (preferring the `--slots-out` slot map, then falling back
 * to a named build's chunk `name` section when `namesDir` is also set).
 */
export function verifyNoSyncLoads(records, options = {}) {
    const maxSyncLoads = Number.isInteger(options.maxSyncLoads) && options.maxSyncLoads >= 0
        ? options.maxSyncLoads
        : 0;
    const manifestFile = options.manifestFile ?? 'split-manifest.json';
    const slotsFile = options.slotsFile ?? null;
    const namesDir = options.namesDir ?? null;
    const list = Array.isArray(records) ? records : [];
    const slotMap = options.slotMap !== undefined && options.slotMap !== null
        ? parseSlotMap(options.slotMap)
        : (slotsFile ? parseSlotMap(readFileSync(slotsFile, 'utf8')) : null);
    let chunkFiles = null;
    const byteCache = new Map();

    if (namesDir) {
        const manPath = join(namesDir, manifestFile);
        if (existsSync(manPath)) {
            const man = JSON.parse(readFileSync(manPath, 'utf8'));
            chunkFiles = new Map();
            if (man.shared?.name && man.shared?.file) chunkFiles.set(man.shared.name, man.shared.file);
            for (const c of man.chunks ?? []) {
                if (c?.name && c?.file) chunkFiles.set(c.name, c.file);
            }
        }
    }

    const resolved = list.map((rec) => {
        if (!rec || rec.function || typeof rec.slot !== 'number') {
            return rec;
        }
        if (slotMap) {
            const entry = slotMap.get(rec.slot);
            if (entry?.symbol && (!entry.chunk || !rec.chunk || entry.chunk === rec.chunk)) {
                return { ...rec, function: entry.symbol };
            }
        }
        if (!chunkFiles) {
            return rec;
        }
        const file = chunkFiles.get(rec.chunk);
        if (!file) return rec;
        let bytes = byteCache.get(file);
        if (bytes === undefined) {
            const full = join(namesDir, file);
            bytes = existsSync(full) ? new Uint8Array(readFileSync(full)) : null;
            byteCache.set(file, bytes);
        }
        if (!bytes) return rec;
        const fnName = readSlotFunctionNameFromBytes(bytes, rec.slot);
        return fnName ? { ...rec, function: fnName } : rec;
    });

    if (resolved.length > maxSyncLoads) {
        return {
            ok: false,
            records: resolved,
            errors: [
                `${formatSyncLoadReport(resolved)} (allowed: ${maxSyncLoads}). `
                + 'Re-record the startup profile or add a --keep rule for the listed function(s).',
            ],
        };
    }
    return { ok: true, records: resolved, errors: [] };
}

function runWebBuild(pkg, extraArgs, outDir) {
    execFileSync('bash', [WEB_BUILD, pkg, '--split', '--no-html', ...extraArgs, '--out', outDir], {
        cwd: REPO_ROOT,
        stdio: 'inherit',
    });
}

function parseCliArgs(argv) {
    const opts = {
        pkg: 'web-split',
        outRoot: null,
        dualGpu: false,
        skipFast: false,
        skipRegression: false,
        keepTmp: false,
        maxMainRawBytes: DEFAULT_BUDGETS.maxMainRawBytes,
        maxMainBrotliBytes: DEFAULT_BUDGETS.maxMainBrotliBytes,
        checkSyncLoads: null,
        slotsFile: null,
        namesDir: null,
        maxSyncLoads: 0,
        checkStability: null,
        changedChunks: [],
        help: false,
    };
    for (let i = 0; i < argv.length; i++) {
        const a = argv[i];
        if (a === '-h' || a === '--help') opts.help = true;
        else if (a === '--package') opts.pkg = argv[++i];
        else if (a === '--out-root') opts.outRoot = argv[++i];
        else if (a === '--dual-gpu') opts.dualGpu = true;
        else if (a === '--skip-fast') opts.skipFast = true;
        else if (a === '--skip-regression') opts.skipRegression = true;
        else if (a === '--keep-tmp') opts.keepTmp = true;
        else if (a === '--max-main-raw') opts.maxMainRawBytes = Number(argv[++i]);
        else if (a === '--max-main-brotli') opts.maxMainBrotliBytes = Number(argv[++i]);
        else if (a === '--check-sync-loads') opts.checkSyncLoads = argv[++i];
        else if (a === '--slots') opts.slotsFile = argv[++i];
        else if (a === '--names-dir') opts.namesDir = argv[++i];
        else if (a === '--max-sync-loads') opts.maxSyncLoads = Number(argv[++i]);
        else if (a === '--check-stability') opts.checkStability = [argv[++i], argv[++i]];
        else if (a === '--changed') opts.changedChunks.push(argv[++i]);
        else throw new Error(`unknown argument: ${a}`);
    }
    return opts;
}

function runCli() {
    const opts = parseCliArgs(process.argv.slice(2));
    if (opts.help) {
        console.log('Usage: node scripts/check-web-split.mjs [--package web-split] [--dual-gpu] [--out-root DIR] [--skip-fast] [--skip-regression] [--keep-tmp] [--max-main-raw BYTES] [--max-main-brotli BYTES]');
        console.log('       node scripts/check-web-split.mjs --check-sync-loads <sync-loads.json> [--slots FILE] [--names-dir DIR] [--max-sync-loads N]');
        console.log('       node scripts/check-web-split.mjs --check-stability <dirA> <dirB> [--changed CHUNK...]');
        return;
    }
    if (opts.checkSyncLoads) {
        const records = JSON.parse(readFileSync(resolve(opts.checkSyncLoads), 'utf8'));
        const res = verifyNoSyncLoads(records, {
            slotsFile: opts.slotsFile ? resolve(opts.slotsFile) : null,
            namesDir: opts.namesDir ? resolve(opts.namesDir) : null,
            maxSyncLoads: opts.maxSyncLoads,
        });
        if (!res.ok) throw new Error(`sync-load check failed:\n${res.errors.join('\n')}`);
        console.log(`[check-web-split] PASS sync_loads=${res.records.length} (allowed<=${opts.maxSyncLoads})`);
        return;
    }
    if (opts.checkStability) {
        const [dirA, dirB] = opts.checkStability;
        if (!dirA || !dirB) throw new Error('--check-stability requires <dirA> <dirB>');
        const res = verifyChunkStability(resolve(dirA), resolve(dirB), {
            changedChunks: opts.changedChunks,
        });
        if (!res.ok) throw new Error(`chunk-stability check failed:\n- ${res.errors.join('\n- ')}`);
        console.log(`[check-web-split] PASS unchanged_chunks=${res.checked.join(',') || '(none)'}`);
        return;
    }

    const workRoot = opts.outRoot ? resolve(opts.outRoot) : mkdtempSync(join(tmpdir(), 'rune-check-web-split-'));
    const ownTmp = !opts.outRoot;
    const baseExtra = opts.dualGpu ? ['--dual-gpu'] : [];
    const verify = (dir, verifyOpts) => (opts.dualGpu
        ? verifyDualSplitBuild(dir, verifyOpts)
        : verifySplitBuild(dir, { ...verifyOpts, requireLoader: true, requireUnstampedLoader: true }));
    try {
        const dirA = join(workRoot, 'stripped-a');
        const dirB = join(workRoot, 'stripped-b');
        const namedDir = join(workRoot, 'named');
        const regDir = join(workRoot, 'planted-regression');

        console.log(`[check-web-split] 1/3 deterministic stripped builds (${opts.pkg}${opts.dualGpu ? ' --dual-gpu' : ''})...`);
        runWebBuild(opts.pkg, baseExtra, dirA);
        runWebBuild(opts.pkg, baseExtra, dirB);

        const checkA = verify(dirA, {
            expectNames: false,
            requireGenericWrapper: true,
            maxMainRawBytes: opts.maxMainRawBytes,
            maxMainBrotliBytes: opts.maxMainBrotliBytes,
        });
        if (!checkA.ok) throw new Error(`stripped build A failed:\n- ${checkA.errors.join('\n- ')}`);
        const checkB = verify(dirB, {
            expectNames: false,
            requireGenericWrapper: true,
            maxMainRawBytes: opts.maxMainRawBytes,
            maxMainBrotliBytes: opts.maxMainBrotliBytes,
        });
        if (!checkB.ok) throw new Error(`stripped build B failed:\n- ${checkB.errors.join('\n- ')}`);
        const det = verifyDeterminism(dirA, dirB);
        if (!det.ok) throw new Error(`determinism check failed:\n- ${det.errors.join('\n- ')}`);
        if (opts.dualGpu) {
            const detGl = verifyDeterminism(dirA, dirB, { manifestFile: 'split-manifest-webgl.json' });
            if (!detGl.ok) throw new Error(`webgl determinism check failed:\n- ${detGl.errors.join('\n- ')}`);
        }

        console.log(`[check-web-split] 2/3 named symbol-ownership build (${opts.pkg} --names${opts.dualGpu ? ' --dual-gpu' : ''})...`);
        runWebBuild(opts.pkg, [...baseExtra, '--names'], namedDir);
        const named = verify(namedDir, {
            expectNames: true,
            requireGenericWrapper: true,
            checkBudgets: false,
        });
        if (!named.ok) throw new Error(`named symbol-ownership check failed:\n- ${named.errors.join('\n- ')}`);

        if (!opts.skipFast) {
            const fastDir = join(workRoot, 'fast');
            console.log(`[check-web-split] fast split preset build (${opts.pkg} --fast)...`);
            runWebBuild(opts.pkg, ['--fast'], fastDir);
            const fast = verifySplitBuild(fastDir, {
                expectNames: false,
                requireLoader: true,
                requireUnstampedLoader: true,
                checkBudgets: false,
            });
            if (!fast.ok) throw new Error(`fast split preset check failed:\n- ${fast.errors.join('\n- ')}`);
        }

        if (!opts.skipRegression) {
            console.log(`[check-web-split] 3/3 planted-regression self-check (${opts.pkg} --features planted-regression)...`);
            runWebBuild(opts.pkg, ['--names', '--features', 'planted-regression'], regDir);
            const reg = verifySplitBuild(regDir, {
                expectNames: true,
                requireLoader: true,
                requireUnstampedLoader: true,
                checkBudgets: false,
            });
            const caughtLeak = !reg.ok && reg.errors.some((e) => e.includes('app_bg.wasm leaked'));
            if (!caughtLeak) {
                throw new Error(
                    `planted-regression self-check FAILED: expected app_bg.wasm leak rejection, got ok=${reg.ok}, errors=${JSON.stringify(reg.errors)}`,
                );
            }
        }

        const primarySummary = opts.dualGpu ? checkA.webgpu.summary : checkA.summary;
        const extraMsg = opts.dualGpu
            ? ` webgl_build_id=${checkA.webgl.summary.buildId} webgl_raw=${checkA.webgl.summary.mainRawBytes}`
            : '';
        console.log(
            `[check-web-split] PASS build_id=${primarySummary.buildId} main_raw=${primarySummary.mainRawBytes} main_brotli=${primarySummary.mainBrotliBytes} shared=${primarySummary.sharedFile}${extraMsg}`,
        );
    } finally {
        if (ownTmp && !opts.keepTmp) {
            rmSync(workRoot, { recursive: true, force: true });
        }
    }
}

function resolveRealPath(filePath) {
    const resolved = resolve(filePath);
    try {
        return realpathSync(resolved);
    } catch {
        return resolved;
    }
}

function isMain(metaUrl) {
    if (!process.argv[1]) return false;
    const invoked = resolveRealPath(process.argv[1]);
    const current = resolveRealPath(fileURLToPath(metaUrl));
    return process.platform === 'win32'
        ? invoked.toLowerCase() === current.toLowerCase()
        : invoked === current;
}

if (isMain(import.meta.url)) {
    runCli();
}