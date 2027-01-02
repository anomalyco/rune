import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import {
    isSplitCallerStub,
    verifyChunkStability,
    verifyDeterminism,
    verifyNoSyncLoads,
    verifySplitBuild,
} from './check-web-split.mjs';

const CLI = resolve(fileURLToPath(new URL('./check-web-split.mjs', import.meta.url)));

function uleb(n) {
    const out = [];
    let v = n >>> 0;
    do {
        let byte = v & 0x7f;
        v >>>= 7;
        if (v !== 0) byte |= 0x80;
        out.push(byte);
    } while (v !== 0);
    return out;
}

function encodeStr(str) {
    const bytes = [...Buffer.from(str, 'utf8')];
    return [...uleb(bytes.length), ...bytes];
}

function encodeSection(id, payload) {
    return [id, ...uleb(payload.length), ...payload];
}

function encodeCustomSection(name, data) {
    const payload = [...encodeStr(name), ...data];
    return encodeSection(0, payload);
}

function buildTinyWasm({
    funcNames = null,
    buildId = null,
    extraTypes = [],
    imports = [],
    definedTypes = null,
    exports = [],
} = {}) {
    const defTypes = definedTypes ?? new Array(funcNames ? funcNames.length : 1).fill(0);
    const out = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    const types = [[0x60, 0x00, 0x00], ...extraTypes];
    out.push(...encodeSection(1, [...uleb(types.length), ...types.flat()]));
    if (imports.length > 0) {
        const impPayload = [...uleb(imports.length)];
        for (const [mod, name, tyIdx] of imports) {
            impPayload.push(...encodeStr(mod), ...encodeStr(name), 0x00, ...uleb(tyIdx));
        }
        out.push(...encodeSection(2, impPayload));
    }
    if (defTypes.length > 0) {
        out.push(...encodeSection(3, [...uleb(defTypes.length), ...defTypes.flatMap(uleb)]));
    }
    if (exports.length > 0) {
        const expPayload = [...uleb(exports.length)];
        for (const [name, fnIdx] of exports) {
            expPayload.push(...encodeStr(name), 0x00, ...uleb(fnIdx));
        }
        out.push(...encodeSection(7, expPayload));
    }
    if (defTypes.length > 0) {
        const codeBody = [0x02, 0x00, 0x0b];
        const codePayload = [...uleb(defTypes.length)];
        for (let i = 0; i < defTypes.length; i++) codePayload.push(...codeBody);
        out.push(...encodeSection(10, codePayload));
    }

    if (funcNames) {
        const sub = [...uleb(funcNames.length)];
        funcNames.forEach((name, idx) => {
            sub.push(...uleb(idx), ...encodeStr(name));
        });
        out.push(...encodeCustomSection('name', [0x01, ...uleb(sub.length), ...sub]));
    }
    if (buildId) {
        out.push(...encodeCustomSection('rune_build_id', [...Buffer.from(buildId, 'utf8')]));
    }
    return Buffer.from(out);
}

function sha256(buf) {
    return createHash('sha256').update(buf).digest('hex');
}

function writeSplitFixture(dir, {
    buildId = '0123456789abcdef',
    mainNames = null,
    sharedNames = null,
    settingsNames = null,
    dashboardNames = null,
    settingsImports = ['main', 'shared'],
    dashboardImports = ['main', 'shared'],
    includeShared = true,
    chunkBuildId = null,
    mainOpts = {},
    sharedOpts = {},
    settingsOpts = {},
} = {}) {
    const mainBuf = buildTinyWasm({ funcNames: mainNames, buildId, ...mainOpts });
    const sharedBuf = buildTinyWasm({ funcNames: sharedNames, buildId: chunkBuildId, ...sharedOpts });
    const settingsBuf = buildTinyWasm({ funcNames: settingsNames, buildId: chunkBuildId, ...settingsOpts });
    const dashboardBuf = buildTinyWasm({ funcNames: dashboardNames, buildId: chunkBuildId });

    const sharedHash = sha256(sharedBuf);
    const settingsHash = sha256(settingsBuf);
    const dashboardHash = sha256(dashboardBuf);
    const sharedFile = `shared.${sharedHash.slice(0, 12)}.wasm`;
    const settingsFile = `settings.${settingsHash.slice(0, 12)}.wasm`;
    const dashboardFile = `dashboard.${dashboardHash.slice(0, 12)}.wasm`;

    writeFileSync(join(dir, 'app_bg.wasm'), mainBuf);
    if (includeShared) writeFileSync(join(dir, sharedFile), sharedBuf);
    writeFileSync(join(dir, settingsFile), settingsBuf);
    writeFileSync(join(dir, dashboardFile), dashboardBuf);
    writeFileSync(join(dir, 'chunk-loader.js'), '// loader\n');

    const manifest = {
        build_id: buildId,
        main: {
            file: 'app_bg.wasm',
            hash: sha256(mainBuf),
            sha256: sha256(mainBuf),
            raw_bytes: mainBuf.length,
            brotli_bytes: mainBuf.length,
        },
        shared: includeShared
            ? {
                name: 'shared',
                file: sharedFile,
                hash: sharedHash,
                sha256: sharedHash,
                raw_bytes: sharedBuf.length,
                brotli_bytes: sharedBuf.length,
                imports: ['main'],
                split_points: [],
            }
            : null,
        chunks: [
            {
                name: 'dashboard',
                file: dashboardFile,
                hash: dashboardHash,
                sha256: dashboardHash,
                raw_bytes: dashboardBuf.length,
                brotli_bytes: dashboardBuf.length,
                imports: dashboardImports,
                split_points: ['__rune_split_impl_dashboard_load_dashboard_deadbeef'],
            },
            {
                name: 'settings',
                file: settingsFile,
                hash: settingsHash,
                sha256: settingsHash,
                raw_bytes: settingsBuf.length,
                brotli_bytes: settingsBuf.length,
                imports: settingsImports,
                split_points: ['__rune_split_impl_settings_load_settings_cafebabe'],
            },
        ],
    };
    writeFileSync(join(dir, 'split-manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);
    return manifest;
}

function withTempDir(fn) {
    const dir = mkdtempSync(join(tmpdir(), 'check-web-split-test-'));
    try {
        return fn(dir);
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
}

test('isSplitCallerStub allows only caller-side load_settings/load_dashboard wrappers', () => {
    assert.equal(isSplitCallerStub('<web_split::settings::load_settings::{{closure}} as core::future::future::Future>::poll'), true);
    assert.equal(isSplitCallerStub('core::ptr::drop_in_place<web_split::dashboard::load_dashboard::{{closure}}>'), true);
    assert.equal(isSplitCallerStub('web_split::settings::planted_shell_leak_probe'), false);
    assert.equal(isSplitCallerStub('web_split::settings::render_settings'), false);
    assert.equal(isSplitCallerStub('web_split::shared::shared_section_card'), false);
});

test('verifySplitBuild passes clean stripped build and enforces stripping, shared import, and ceilings', () => {
    withTempDir((dir) => {
        writeSplitFixture(dir);
        const ok = verifySplitBuild(dir, { expectNames: false, requireLoader: true });
        assert.equal(ok.ok, true, `expected clean stripped build to pass: ${ok.errors.join('; ')}`);

        const overBudget = verifySplitBuild(dir, { expectNames: false, maxMainRawBytes: 8 });
        assert.equal(overBudget.ok, false);
        assert.ok(overBudget.errors.some((e) => e.includes('exceeds ceiling')));

        // Manifest brotli_bytes tampering must not bypass measured disk brotli enforcement.
        const manPath = join(dir, 'split-manifest.json');
        const tampered = JSON.parse(readFileSync(manPath, 'utf8'));
        tampered.main.brotli_bytes = 1;
        writeFileSync(manPath, `${JSON.stringify(tampered, null, 2)}\n`);
        const overBrotli = verifySplitBuild(dir, { expectNames: false, maxMainBrotliBytes: 4 });
        assert.equal(overBrotli.ok, false);
        assert.ok(overBrotli.errors.some((e) => e.includes('brotli size') && e.includes('exceeds ceiling')));

        // Unavailable brotli measurement MUST fail closed (never silently pass).
        const noBrotli = verifySplitBuild(dir, { expectNames: false, measureBrotli: () => null });
        assert.equal(noBrotli.ok, false);
        assert.ok(noBrotli.errors.some((e) => e.includes('fail-closed budget check')));
    });

    withTempDir((dir) => {
        writeSplitFixture(dir, { settingsNames: ['web_split::settings::render_settings'], settingsImports: ['main'] });
        const bad = verifySplitBuild(dir, { expectNames: false });
        assert.equal(bad.ok, false);
        assert.ok(bad.errors.some((e) => e.includes('retained `name` custom section')));
        assert.ok(bad.errors.some((e) => e.includes('does not declare "shared"')));
    });
});

test('verifySplitBuild enforces exact symbol ownership and rejects planted-regression leaks', () => {
    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainNames: [
                'web_split::view',
                '__rune_split_trampoline___rune_split_impl_settings_load_settings_cafebabe',
                '<web_split::settings::load_settings::{{closure}} as core::future::future::Future>::poll',
                '<web_split::dashboard::load_dashboard::{{closure}} as core::future::future::Future>::poll',
            ],
            sharedNames: ['web_split::shared::shared_section_card', 'web_split::shared::shared_kv_table'],
            settingsNames: ['web_split::settings::build_module', 'web_split::settings::render_settings'],
            dashboardNames: ['web_split::dashboard::build_module', 'web_split::dashboard::render_dashboard'],
        });
        const ok = verifySplitBuild(dir, { expectNames: true, requireLoader: true });
        assert.equal(ok.ok, true, `expected clean named build to pass: ${ok.errors.join('; ')}`);
    });

    // Planted leak in app_bg.wasm MUST be rejected.
    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainNames: ['web_split::view', 'web_split::settings::planted_shell_leak_probe'],
            sharedNames: ['web_split::shared::shared_section_card'],
            settingsNames: ['web_split::settings::render_settings'],
            dashboardNames: ['web_split::dashboard::render_dashboard'],
        });
        const leaked = verifySplitBuild(dir, { expectNames: true });
        assert.equal(leaked.ok, false);
        assert.ok(leaked.errors.some((e) => e.includes('app_bg.wasm leaked') && e.includes('planted_shell_leak_probe')));
    });

    // Cross-chunk leakage (shared duplicated in settings, or dashboard inside settings) MUST be rejected.
    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainNames: ['web_split::view'],
            sharedNames: ['web_split::shared::shared_section_card'],
            settingsNames: ['web_split::settings::render_settings', 'web_split::shared::shared_badge_pill'],
            dashboardNames: ['web_split::dashboard::render_dashboard'],
        });
        const dup = verifySplitBuild(dir, { expectNames: true });
        assert.equal(dup.ok, false);
        assert.ok(dup.errors.some((e) => e.includes('chunk "settings" contains forbidden web_split::shared::')));
    });
});

test('verifyDeterminism passes identical builds and rejects hash or byte drift', () => {
    withTempDir((dirA) => {
        withTempDir((dirB) => {
            writeSplitFixture(dirA);
            writeSplitFixture(dirB);
            assert.equal(verifyDeterminism(dirA, dirB).ok, true);

            writeSplitFixture(dirB, { buildId: 'fedcba9876543210' });
            const drift = verifyDeterminism(dirA, dirB);
            assert.equal(drift.ok, false);
            assert.ok(drift.errors.some((e) => e.includes('build_id drift')));
        });
    });
});

test('verifyDualSplitBuild validates paired WebGPU + WebGL2 manifests, unstamped chunk-loader.js, BUILD_VERSIONS, and chunk-set parity (#8004/#8006)', async () => {
    const { verifyDualSplitBuild } = await import('./check-web-split.mjs');

    function writeDualFixture(dir, {
        gpuBuildId = '0123456789abcdef',
        glBuildId = 'fedcba9876543210',
        glChunkTag = 'webgl',
        glExtraChunk = false,
        stampChunkLoader = false,
        includeManifestVersions = true,
    } = {}) {
        writeSplitFixture(dir, { buildId: gpuBuildId });
        writeFileSync(
            join(dir, 'chunk-loader.js'),
            stampChunkLoader ? 'const SPLIT_MANIFEST = {"build_id":"0123456789abcdef"};\n' : 'const SPLIT_MANIFEST = null;\n',
        );
        const versions = includeManifestVersions
            ? {
                chunkLoader: 'aaaa1111bbbb2222',
                webgpu: { js: '1111', wasm: '2222', manifest: '3333' },
                webgl: { js: '4444', wasm: '5555', manifest: '6666' },
            }
            : {
                webgpu: { js: '1111', wasm: '2222' },
                webgl: { js: '4444', wasm: '5555' },
            };
        writeFileSync(join(dir, 'loader.js'), `const BUILD_VERSIONS = ${JSON.stringify(versions)};\n`);

        const mainBuf = buildTinyWasm({ buildId: glBuildId });
        const sharedBuf = buildTinyWasm({});
        const settingsBuf = buildTinyWasm({});
        const dashboardBuf = buildTinyWasm({});
        const sharedHash = sha256(sharedBuf);
        const settingsHash = sha256(settingsBuf);
        const dashboardHash = sha256(dashboardBuf);
        const tagPart = glChunkTag ? `.${glChunkTag}` : '';
        const sharedFile = `shared${tagPart}.${sharedHash.slice(0, 12)}.wasm`;
        const settingsFile = `settings${tagPart}.${settingsHash.slice(0, 12)}.wasm`;
        const dashboardFile = `dashboard${tagPart}.${dashboardHash.slice(0, 12)}.wasm`;

        writeFileSync(join(dir, 'app-webgl_bg.wasm'), mainBuf);
        writeFileSync(join(dir, sharedFile), sharedBuf);
        writeFileSync(join(dir, settingsFile), settingsBuf);
        writeFileSync(join(dir, dashboardFile), dashboardBuf);

        const chunks = [
            {
                name: 'dashboard',
                file: dashboardFile,
                hash: dashboardHash,
                sha256: dashboardHash,
                raw_bytes: dashboardBuf.length,
                brotli_bytes: dashboardBuf.length,
                imports: ['main', 'shared'],
                split_points: ['__rune_split_impl_dashboard'],
            },
            {
                name: 'settings',
                file: settingsFile,
                hash: settingsHash,
                sha256: settingsHash,
                raw_bytes: settingsBuf.length,
                brotli_bytes: settingsBuf.length,
                imports: ['main', 'shared'],
                split_points: ['__rune_split_impl_settings'],
            },
        ];
        if (glExtraChunk) {
            const extraBuf = buildTinyWasm({});
            const extraHash = sha256(extraBuf);
            const extraFile = `extra${tagPart}.${extraHash.slice(0, 12)}.wasm`;
            writeFileSync(join(dir, extraFile), extraBuf);
            chunks.push({
                name: 'extra',
                file: extraFile,
                hash: extraHash,
                sha256: extraHash,
                raw_bytes: extraBuf.length,
                brotli_bytes: extraBuf.length,
                imports: ['main', 'shared'],
                split_points: ['__rune_split_impl_extra'],
            });
        }
        const glManifest = {
            build_id: glBuildId,
            ...(glChunkTag ? { chunk_tag: glChunkTag } : {}),
            main: {
                file: 'app-webgl_bg.wasm',
                hash: sha256(mainBuf),
                sha256: sha256(mainBuf),
                raw_bytes: mainBuf.length,
                brotli_bytes: mainBuf.length,
            },
            shared: {
                name: 'shared',
                file: sharedFile,
                hash: sharedHash,
                sha256: sharedHash,
                raw_bytes: sharedBuf.length,
                brotli_bytes: sharedBuf.length,
                imports: ['main'],
                split_points: [],
            },
            chunks,
        };
        writeFileSync(join(dir, 'split-manifest-webgl.json'), `${JSON.stringify(glManifest, null, 2)}\n`);
    }

    withTempDir((dir) => {
        writeDualFixture(dir);
        const res = verifyDualSplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, true, `expected dual split fixture to pass: ${res.errors.join('; ')}`);
    });

    withTempDir((dir) => {
        writeDualFixture(dir, { stampChunkLoader: true });
        const res = verifyDualSplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(res.errors.some((e) => e.includes('must remain unstamped')));
    });

    withTempDir((dir) => {
        writeDualFixture(dir, { glExtraChunk: true });
        const res = verifyDualSplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(res.errors.some((e) => e.includes('logical chunk sets differ')));
    });

    withTempDir((dir) => {
        writeDualFixture(dir, { includeManifestVersions: false });
        const res = verifyDualSplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(res.errors.some((e) => e.includes('missing chunkLoader hash')));
    });
});

test('verifySplitBuild rejects lingering wasm-bindgen placeholder/unused imports and ABI mismatches', () => {
    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainOpts: { imports: [['__wbindgen_placeholder__', '__wbindgen_describe', 0]] },
        });
        const res = verifySplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(res.errors.some((e) => e.includes('__wbindgen_placeholder__::__wbindgen_describe')));
    });

    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainOpts: { imports: [['wbg', '__wbindgen_object_drop_ref_unused', 0]] },
        });
        const res = verifySplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(res.errors.some((e) => e.includes('__wbindgen_object_drop_ref_unused')));
    });

    withTempDir((dir) => {
        writeSplitFixture(dir, {
            mainOpts: {
                extraTypes: [[0x60, 0x01, 0x6f, 0x00]], // (externref) -> ()
                definedTypes: [1],
                exports: [['__rune_host_0', 0]],
            },
            settingsOpts: {
                extraTypes: [[0x60, 0x01, 0x7f, 0x00]], // (i32) -> ()
                imports: [['m', '__rune_host_0', 1]],
            },
        });
        const res = verifySplitBuild(dir, { expectNames: false });
        assert.equal(res.ok, false);
        assert.ok(
            res.errors.some((e) => e.includes('chunk "settings"') && e.includes('failed WebAssembly.Instance link check')),
            `expected LinkError on externref/i32 mismatch, got: ${JSON.stringify(res.errors)}`,
        );
    });
});

test('verifySplitBuild requireGenericWrapper enforces a linked _w* / __rune_gen_* export/import pair', () => {
    withTempDir((dir) => {
        writeSplitFixture(dir);
        const missing = verifySplitBuild(dir, { expectNames: false, requireGenericWrapper: true });
        assert.equal(missing.ok, false);
        assert.ok(missing.errors.some((e) => e.includes('matched 0 _w* / __rune_gen_* wrapper')));
    });

    for (const bad of ['_m1234ABCD', '_h1234ABCD', '_g0', '_w', '_w_bad', '_w0_0']) {
        withTempDir((dir) => {
            writeSplitFixture(dir, {
                mainOpts: { definedTypes: [0], exports: [[bad, 0]] },
                sharedOpts: { imports: [['m', bad, 0]] },
            });
            const res = verifySplitBuild(dir, { expectNames: false, requireGenericWrapper: true });
            assert.equal(res.ok, false, `expected non-generic export ${bad} to be rejected`);
        });
    }

    for (const name of ['_w0', '_w00', '_w0_1', '_w1234ABCD', '_w1234ABCD_1', '__rune_gen_42']) {
        withTempDir((dir) => {
            writeSplitFixture(dir, {
                mainOpts: { definedTypes: [0], exports: [[name, 0]] },
                sharedOpts: { imports: [['m', name, 0]] },
            });
            const ok = verifySplitBuild(dir, { expectNames: false, requireGenericWrapper: true });
            assert.equal(ok.ok, true, `expected matching ${name} pair to pass: ${ok.errors.join('; ')}`);
        });
    }
});

test('CLI runs when invoked through a symlinked path without firing on import (#9717)', () => {
    withTempDir((dir) => {
        const scriptsDirLink = join(dir, 'scripts-link');
        symlinkSync(dirname(CLI), scriptsDirLink, process.platform === 'win32' ? 'junction' : 'dir');
        const cliViaDirLink = join(scriptsDirLink, 'check-web-split.mjs');

        const helpOut = execFileSync(process.execPath, [cliViaDirLink, '--help'], { encoding: 'utf8' });
        assert.match(helpOut, /Usage: node scripts\/check-web-split\.mjs/);

        const importerPath = join(dir, 'importer.mjs');
        writeFileSync(
            importerPath,
            `import { DEFAULT_BUDGETS } from ${JSON.stringify(pathToFileURL(cliViaDirLink).href)};\n`
            + 'process.stdout.write(`budget:${DEFAULT_BUDGETS.maxMainRawBytes}\\n`);\n',
        );
        const importOut = execFileSync(process.execPath, [importerPath], { encoding: 'utf8' });
        assert.match(importOut, /^budget:\d+\n$/);
    });
});
test('verifyChunkStability checks untouched chunks stay byte-identical across builds (#12816)', () => {
    withTempDir((dirA) => {
        withTempDir((dirB) => {
            writeSplitFixture(dirA, { buildId: '0123456789abcdef' });
            writeSplitFixture(dirB, {
                buildId: 'fedcba9876543210',
                settingsOpts: { definedTypes: [0, 0] },
            });
            const ok = verifyChunkStability(dirA, dirB, {
                changedChunks: ['settings'],
                requireChanged: true,
            });
            assert.equal(ok.ok, true, ok.errors.join('; '));

            const fail = verifyChunkStability(dirA, dirB);
            assert.equal(fail.ok, false);
            assert.ok(fail.errors.some((e) => e.includes('"settings"')));
        });
    });
});

test('verifyNoSyncLoads fails on unexpected loads and resolves stripped slots from namesDir (#12818)', () => {
    assert.equal(verifyNoSyncLoads([]).ok, true);
    withTempDir((namesDir) => {
        const nameSub = [1, 0, ...encodeStr('web_split::settings::cold_init')];
        const coldBytes = Buffer.from([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSection(1, [1, 0x60, 0, 0]),
            ...encodeSection(3, [1, 0]),
            ...encodeSection(9, [1, 0x00, 0x41, 5, 0x0b, 1, 0]),
            ...encodeSection(10, [1, 2, 0, 0x0b]),
            ...encodeCustomSection('name', [0x01, ...uleb(nameSub.length), ...nameSub]),
        ]);
        const file = 'cold-0.123456789abc.wasm';
        writeFileSync(join(namesDir, file), coldBytes);
        writeFileSync(join(namesDir, 'split-manifest.json'), JSON.stringify({
            build_id: '0123456789abcdef',
            chunks: [{ name: 'cold-0', file }],
        }));

        const res = verifyNoSyncLoads(
            [{ chunk: 'cold-0', bytes: 128, fetchMs: 1.2, compileMs: 3.4, slot: 5, function: null }],
            { namesDir },
        );
        assert.equal(res.ok, false);
        assert.equal(res.records[0].function, 'web_split::settings::cold_init');
        assert.match(res.errors[0], /web_split::settings::cold_init/);
    });
});

test('verifyNoSyncLoads and CLI --check-sync-loads resolve stripped slots from --slots sidecar (#14101)', () => {
    withTempDir((dir) => {
        const slotsFile = join(dir, 'slots.tsv');
        const syncLoadsFile = join(dir, 'sync-loads.json');
        writeFileSync(
            slotsFile,
            '# rune-split-slots-v1\n5\tcold-0\tweb_split::settings::cold_init\n9\tcold-1\tweb_split::other\n',
        );
        const records = [
            { chunk: 'cold-0', bytes: 128, fetchMs: 1.2, compileMs: 3.4, slot: 5, function: null },
        ];
        writeFileSync(syncLoadsFile, JSON.stringify(records));

        const res = verifyNoSyncLoads(records, { slotsFile });
        assert.equal(res.ok, false);
        assert.equal(res.records[0].function, 'web_split::settings::cold_init');
        assert.match(res.errors[0], /web_split::settings::cold_init/);

        const fromObj = verifyNoSyncLoads(records, { slotMap: { 5: 'web_split::inline_fn' } });
        assert.equal(fromObj.ok, false);
        assert.equal(fromObj.records[0].function, 'web_split::inline_fn');

        // Stale slot map pointing at a different chunk must not misattribute.
        const mismatched = verifyNoSyncLoads(
            [{ chunk: 'cold-9', bytes: 128, fetchMs: 1.0, compileMs: 1.0, slot: 5, function: null }],
            { slotsFile },
        );
        assert.equal(mismatched.ok, false);
        assert.equal(mismatched.records[0].function, null);
        assert.match(mismatched.errors[0], /<table slot 5>/);

        // CLI end-to-end: fails with resolved function name and no --names-dir.
        assert.throws(
            () => execFileSync(process.execPath, [CLI, '--check-sync-loads', syncLoadsFile, '--slots', slotsFile], {
                encoding: 'utf8',
                stdio: ['ignore', 'pipe', 'pipe'],
            }),
            (err) => {
                const out = `${err.stdout ?? ''}${err.stderr ?? ''}`;
                assert.match(out, /web_split::settings::cold_init/);
                return true;
            },
        );
    });
});
