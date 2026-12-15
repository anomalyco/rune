#!/usr/bin/env node
// Verifies end-to-end WebAssembly code-splitting output for `examples/web-split`.
// Exports pure `verifySplitBuild()` and `verifyDeterminism()` for unit tests and runs a 3-stage
// real-build CLI check (determinism + stripped ceilings, named symbol ownership, planted leak rejection).

import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { measureBrotliSize, parseWasm } from './wasm-size-report.mjs';

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(SCRIPT_DIR, '..');
const WEB_BUILD = join(SCRIPT_DIR, 'web-build.sh');

export const DEFAULT_BUDGETS = Object.freeze({
    maxMainRawBytes: 4 * 1024 * 1024,
    maxMainBrotliBytes: 1200 * 1024,
});

const SPLIT_SUBMODULE_RE = /\bweb_split::(settings|dashboard|shared)::/;
const CALLER_STUB_RE = /\bweb_split::(?:settings::load_settings|dashboard::load_dashboard)\b/g;
const CHUNK_FILE_RE = /^[a-z0-9][a-z0-9_-]*\.[0-9a-f]{12}\.wasm$/;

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
export function verifySplitBuild(dir, options = {}) {
    const {
        expectNames = false,
        expectedChunks = ['dashboard', 'settings'],
        requireShared = true,
        requireLoader = false,
        checkBudgets = !expectNames,
        maxMainRawBytes = DEFAULT_BUDGETS.maxMainRawBytes,
        maxMainBrotliBytes = DEFAULT_BUDGETS.maxMainBrotliBytes,
        measureBrotli = measureBrotliSize,
    } = options;

    const errors = [];
    const manifestPath = join(dir, 'split-manifest.json');
    if (!existsSync(manifestPath)) {
        return { ok: false, errors: [`missing split-manifest.json in ${dir}`], manifest: null, summary: null };
    }

    let manifest;
    try {
        manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
    } catch (err) {
        return { ok: false, errors: [`invalid split-manifest.json: ${err.message}`], manifest: null, summary: null };
    }

    if (typeof manifest.build_id !== 'string' || !/^[0-9a-f]{16}$/.test(manifest.build_id)) {
        errors.push(`invalid manifest.build_id: ${JSON.stringify(manifest.build_id)}`);
    }
    if (requireLoader && !existsSync(join(dir, 'chunk-loader.js'))) {
        errors.push('missing chunk-loader.js in split build output');
    }

    const mainMeta = manifest.main;
    if (!mainMeta || mainMeta.file !== 'app_bg.wasm') {
        errors.push(`expected manifest.main.file === "app_bg.wasm", got ${JSON.stringify(mainMeta?.file)}`);
    }
    const mainArt = readArtifact(dir, mainMeta?.file ?? 'app_bg.wasm', 'main', errors);
    let mainBrotliBytes = null;
    if (mainArt) {
        if (mainMeta?.sha256 && mainMeta.sha256 !== mainArt.sha256) {
            errors.push(`main sha256 mismatch: manifest=${mainMeta.sha256}, disk=${mainArt.sha256}`);
        }
        if (!hasCustomSection(mainArt.parsed, 'rune_build_id')) {
            errors.push('app_bg.wasm is missing rune_build_id custom section');
        }
        if (expectNames && !mainArt.parsed.hasNameSection) {
            errors.push('app_bg.wasm is missing expected `name` custom section (--names build)');
        }
        if (!expectNames && mainArt.parsed.hasNameSection) {
            errors.push('app_bg.wasm retained `name` custom section in stripped release build');
        }
        if (typeof mainMeta?.raw_bytes === 'number' && mainMeta.raw_bytes !== mainArt.bytes.length) {
            errors.push(`main raw_bytes mismatch: manifest=${mainMeta.raw_bytes}, disk=${mainArt.bytes.length}`);
        }
        const brFilePath = join(dir, `${mainMeta?.file ?? 'app_bg.wasm'}.br`);
        mainBrotliBytes = existsSync(brFilePath)
            ? readFileSync(brFilePath).length
            : measureBrotli(mainArt.bytes);
        if (checkBudgets) {
            if (!Number.isFinite(maxMainRawBytes) || maxMainRawBytes <= 0) {
                errors.push(`invalid maxMainRawBytes ceiling: ${String(maxMainRawBytes)}`);
            } else if (!Number.isFinite(mainArt.bytes.length) || mainArt.bytes.length <= 0) {
                errors.push('app_bg.wasm raw size could not be measured (fail-closed budget check)');
            } else if (mainArt.bytes.length > maxMainRawBytes) {
                errors.push(`app_bg.wasm raw size ${mainArt.bytes.length} exceeds ceiling ${maxMainRawBytes}`);
            }
            if (!Number.isFinite(maxMainBrotliBytes) || maxMainBrotliBytes <= 0) {
                errors.push(`invalid maxMainBrotliBytes ceiling: ${String(maxMainBrotliBytes)}`);
            } else if (!Number.isFinite(mainBrotliBytes) || mainBrotliBytes <= 0) {
                errors.push('app_bg.wasm brotli size could not be measured (fail-closed budget check)');
            } else if (mainBrotliBytes > maxMainBrotliBytes) {
                errors.push(`app_bg.wasm brotli size ${mainBrotliBytes} exceeds ceiling ${maxMainBrotliBytes}`);
            }
        }
        if (expectNames) {
            const leaked = mainArt.parsed.functions
                .map((f) => f.name)
                .filter((name) => SPLIT_SUBMODULE_RE.test(name) && !isSplitCallerStub(name));
            if (leaked.length > 0) {
                errors.push(
                    `app_bg.wasm leaked ${leaked.length} split-chunk symbol(s): ${leaked.slice(0, 6).join(', ')}`,
                );
            }
        }
    }

    let sharedArt = null;
    if (requireShared) {
        if (!manifest.shared || manifest.shared.name !== 'shared') {
            errors.push('manifest.shared is missing (expected auto-extracted shared chunk)');
        } else {
            if (!CHUNK_FILE_RE.test(manifest.shared.file)) {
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
        if (!CHUNK_FILE_RE.test(meta.file) || !meta.file.startsWith(`${name}.`)) {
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
export function verifyDeterminism(dirA, dirB) {
    const errors = [];
    const manTextA = readFileSync(join(dirA, 'split-manifest.json'), 'utf8');
    const manTextB = readFileSync(join(dirB, 'split-manifest.json'), 'utf8');
    const manA = JSON.parse(manTextA);
    const manB = JSON.parse(manTextB);

    if (manA.build_id !== manB.build_id) {
        errors.push(`build_id drift across identical builds: ${manA.build_id} !== ${manB.build_id}`);
    }
    if (manTextA !== manTextB) {
        errors.push('split-manifest.json bytes differ across identical builds');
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
        skipRegression: false,
        keepTmp: false,
        maxMainRawBytes: DEFAULT_BUDGETS.maxMainRawBytes,
        maxMainBrotliBytes: DEFAULT_BUDGETS.maxMainBrotliBytes,
        help: false,
    };
    for (let i = 0; i < argv.length; i++) {
        const a = argv[i];
        if (a === '-h' || a === '--help') opts.help = true;
        else if (a === '--package') opts.pkg = argv[++i];
        else if (a === '--out-root') opts.outRoot = argv[++i];
        else if (a === '--skip-regression') opts.skipRegression = true;
        else if (a === '--keep-tmp') opts.keepTmp = true;
        else if (a === '--max-main-raw') opts.maxMainRawBytes = Number(argv[++i]);
        else if (a === '--max-main-brotli') opts.maxMainBrotliBytes = Number(argv[++i]);
        else throw new Error(`unknown argument: ${a}`);
    }
    return opts;
}

function runCli() {
    const opts = parseCliArgs(process.argv.slice(2));
    if (opts.help) {
        console.log('Usage: node scripts/check-web-split.mjs [--package web-split] [--out-root DIR] [--skip-regression] [--keep-tmp] [--max-main-raw BYTES] [--max-main-brotli BYTES]');
        return;
    }

    const workRoot = opts.outRoot ? resolve(opts.outRoot) : mkdtempSync(join(tmpdir(), 'rune-check-web-split-'));
    const ownTmp = !opts.outRoot;
    try {
        const dirA = join(workRoot, 'stripped-a');
        const dirB = join(workRoot, 'stripped-b');
        const namedDir = join(workRoot, 'named');
        const regDir = join(workRoot, 'planted-regression');

        console.log(`[check-web-split] 1/3 deterministic stripped builds (${opts.pkg})...`);
        runWebBuild(opts.pkg, [], dirA);
        runWebBuild(opts.pkg, [], dirB);

        const checkA = verifySplitBuild(dirA, {
            expectNames: false,
            requireLoader: true,
            maxMainRawBytes: opts.maxMainRawBytes,
            maxMainBrotliBytes: opts.maxMainBrotliBytes,
        });
        if (!checkA.ok) throw new Error(`stripped build A failed:\n- ${checkA.errors.join('\n- ')}`);
        const checkB = verifySplitBuild(dirB, {
            expectNames: false,
            requireLoader: true,
            maxMainRawBytes: opts.maxMainRawBytes,
            maxMainBrotliBytes: opts.maxMainBrotliBytes,
        });
        if (!checkB.ok) throw new Error(`stripped build B failed:\n- ${checkB.errors.join('\n- ')}`);
        const det = verifyDeterminism(dirA, dirB);
        if (!det.ok) throw new Error(`determinism check failed:\n- ${det.errors.join('\n- ')}`);

        console.log(`[check-web-split] 2/3 named symbol-ownership build (${opts.pkg} --names)...`);
        runWebBuild(opts.pkg, ['--names'], namedDir);
        const named = verifySplitBuild(namedDir, {
            expectNames: true,
            requireLoader: true,
            checkBudgets: false,
        });
        if (!named.ok) throw new Error(`named symbol-ownership check failed:\n- ${named.errors.join('\n- ')}`);

        if (!opts.skipRegression) {
            console.log(`[check-web-split] 3/3 planted-regression self-check (${opts.pkg} --features planted-regression)...`);
            runWebBuild(opts.pkg, ['--names', '--features', 'planted-regression'], regDir);
            const reg = verifySplitBuild(regDir, {
                expectNames: true,
                requireLoader: true,
                checkBudgets: false,
            });
            const caughtLeak = !reg.ok && reg.errors.some((e) => e.includes('app_bg.wasm leaked'));
            if (!caughtLeak) {
                throw new Error(
                    `planted-regression self-check FAILED: expected app_bg.wasm leak rejection, got ok=${reg.ok}, errors=${JSON.stringify(reg.errors)}`,
                );
            }
        }

        console.log(
            `[check-web-split] PASS build_id=${checkA.summary.buildId} main_raw=${checkA.summary.mainRawBytes} main_brotli=${checkA.summary.mainBrotliBytes} shared=${checkA.summary.sharedFile}`,
        );
    } finally {
        if (ownTmp && !opts.keepTmp) {
            rmSync(workRoot, { recursive: true, force: true });
        }
    }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
    runCli();
}