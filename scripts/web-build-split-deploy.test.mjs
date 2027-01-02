import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';
import { brotliCompressSync, brotliDecompressSync, constants as zlibConstants, gunzipSync } from 'node:zlib';

const SCRIPT = resolve(fileURLToPath(new URL('./web-build.sh', import.meta.url)));
const toPosix = (p) => p.replace(/\\/g, '/');
const sha256 = (buf) => createHash('sha256').update(buf).digest('hex');
const sha256_16 = (filePath) => sha256(readFileSync(filePath)).slice(0, 16);

function makeStubWorkspace({ largeJs = false, withSnippet = false, withOptTools = false } = {}) {
    const dir = mkdtempSync(join(tmpdir(), 'rune-wb-deploy-'));
    const bin = join(dir, 'bin');
    const target = join(dir, 'target');
    const out = join(dir, 'out');
    const revFile = join(dir, 'rev');
    mkdirSync(bin, { recursive: true });
    mkdirSync(target, { recursive: true });
    writeFileSync(revFile, 'a');

    writeFileSync(join(dir, 'Cargo.lock'), '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n');
    writeFileSync(join(dir, 'Cargo.toml'), '[package]\nname = "demo"\nversion = "0.1.0"\n');

    const meta = JSON.stringify({
        workspace_root: dir,
        target_directory: target,
        packages: [{
            name: 'demo',
            manifest_path: join(dir, 'Cargo.toml'),
            dependencies: [],
            targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
        }],
    });

    const cargoPath = join(bin, 'cargo');
    writeFileSync(cargoPath, `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" ]]; then
    cat <<'JSON'
${meta}
JSON
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then
    printf '%s\\n' "$@" > "${toPosix(join(dir, 'cargo-args'))}"
    printf '%s\\n' "\${RUSTFLAGS:-}" > "${toPosix(join(dir, 'cargo-rustflags'))}"
    profile=release
    for ((i = 1; i <= $#; i++)); do
        if [[ "\${!i}" == "--profile" ]]; then
            next=$((i + 1))
            profile="\${!next}"
        fi
    done
    artifact_dir="${toPosix(target)}/wasm32-unknown-unknown/\${profile}"
    mkdir -p "$artifact_dir"
    rev=$(cat "${toPosix(revFile)}")
    python3 - "$artifact_dir/demo.wasm" "$rev" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
rev = sys.argv[2].encode("ascii")
# Valid wasm header + custom section "pad" with compressible payload keyed by rev.
name = b"pad"
payload = bytes([len(name)]) + name + (rev * 64)
p.write_bytes(b"\\x00asm\\x01\\x00\\x00\\x00\\x00" + bytes([len(payload)]) + payload)
PY
    : > "$artifact_dir/demo.d"
    exit 0
fi
echo "unexpected cargo args: $*" >&2
exit 1
`);
    chmodSync(cargoPath, 0o755);

    const bindgenPath = join(bin, 'wasm-bindgen');
    const jsPad = largeJs ? `// ${'x'.repeat(1400)}\\n` : '';
    writeFileSync(bindgenPath, `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then
    echo "wasm-bindgen 0.2.129"
    exit 0
fi
printf '%s\\n' "$@" > "${toPosix(join(dir, 'bindgen-args'))}"
out_dir=
out_name=
in_wasm=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        --target) shift 2 ;;
        --*) shift ;;
        *) in_wasm=$1; shift ;;
    esac
done
mkdir -p "$out_dir"
rev=$(cat "${toPosix(revFile)}")
if ${withSnippet ? 'true' : 'false'}; then
    mkdir -p "$out_dir/snippets/demo-0000000000000000"
    printf 'export const v = "%s";\\n' "$rev" > "$out_dir/snippets/demo-0000000000000000/inline0.js"
    printf 'import { v } from "./snippets/demo-0000000000000000/inline0.js";\\n${jsPad}export default async function init() { return { v }; }\\n' > "$out_dir/\${out_name}.js"
else
    printf '${jsPad}export default async function init() { return { rev: "%s" }; }\\n' "$rev" > "$out_dir/\${out_name}.js"
fi
cp "$in_wasm" "$out_dir/\${out_name}_bg.wasm"
`);
    chmodSync(bindgenPath, 0o755);

    const runePath = join(bin, 'rune');
    writeFileSync(runePath, `#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$@" >> "${toPosix(join(dir, 'rune-args'))}"
printf -- '---\\n' >> "${toPosix(join(dir, 'rune-args'))}"
shift # "split"
instrument=false
finalize_dir=
out_dir=
out_file=
in_wasm=
profiles=()
while (($#)); do
    case "$1" in
        --instrument) instrument=true; shift ;;
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir) out_dir=$2; shift 2 ;;
        -o|--out) out_file=$2; shift 2 ;;
        --profile) profiles+=("$2"); shift 2 ;;
        --keep|--max-chunk-bytes|--chunk-tag|--manifest) shift 2 ;;
        --pre-opt|--no-default-keep) shift ;;
        *) in_wasm=$1; shift ;;
    esac
done
if $instrument; then
    cp "$in_wasm" "$out_file"
    exit 0
fi
if [[ -n $finalize_dir ]]; then
    exit 0
fi
for pf in \${profiles[@]+"\${profiles[@]}"}; do
    if grep -q "BAD_HASH" "$pf" 2>/dev/null; then
        echo "split profile \`$pf\` hash deadbeefdeadbeef does not match input wasm 0123456789abcdef" >&2
        exit 1
    fi
done
mkdir -p "$out_dir"
rev=$(cat "${toPosix(revFile)}")
python3 - "$out_dir" "$in_wasm" "$rev" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
in_bytes = pathlib.Path(sys.argv[2]).read_bytes()
rev = sys.argv[3]
h12 = (rev * 12)[:12]
cf = f"settings.{h12}.wasm"
(out / "main.wasm").write_bytes(in_bytes)
(out / cf).write_bytes(in_bytes)
man = {
    "build_id": (rev * 16)[:16],
    "main": {"file": "main.wasm", "hash": "0" * 64, "raw_bytes": len(in_bytes), "brotli_bytes": None},
    "shared": None,
    "chunks": [{
        "name": "settings",
        "file": cf,
        "hash": "1" * 64,
        "raw_bytes": len(in_bytes),
        "brotli_bytes": None,
        "imports": ["main"],
        "split_points": [],
    }],
}
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`);
    chmodSync(runePath, 0o755);

    if (withOptTools) {
        for (const tool of ['wasm-opt', 'esbuild']) {
            const p = join(bin, tool);
            writeFileSync(p, `#!/usr/bin/env bash
echo "called: $*" >> "${toPosix(join(dir, `${tool}-called`))}"
exit 99
`);
            chmodSync(p, 0o755);
        }
    }

    return {
        dir,
        out,
        revFile,
        env: {
            ...process.env,
            CARGO: toPosix(cargoPath),
            RUNE_CLI: toPosix(runePath),
            PATH: `${bin}${delimiter}${process.env.PATH ?? ''}`,
        },
    };
}

function runBuild(ws, args) {
    return execFileSync('bash', [SCRIPT, 'demo', ...args, '--out', ws.out], {
        cwd: ws.dir,
        env: ws.env,
        encoding: 'utf8',
        stdio: 'pipe',
    });
}

test('--help documents new flags and invalid combinations fail fast', () => {
    const help = execFileSync('bash', [SCRIPT, '--help'], { encoding: 'utf8' });
    for (const flag of ['--fast', '--instrument', '--profile', '--keep', '--no-default-keep', '--max-chunk-bytes', '--precompress', '--sw']) {
        assert.ok(help.includes(flag), `--help missing ${flag}`);
    }

    const ws = makeStubWorkspace();
    try {
        const prof = join(ws.dir, 'ok.prof');
        writeFileSync(prof, 'def:0\n');
        const cases = [
            [['--fast'], /--fast requires --split/],
            [['--split', '--fast', '--size'], /--fast cannot be combined with --size/],
            [['--split', '--fast', '--dev'], /--fast cannot be combined with --dev/],
            [['--instrument'], /--instrument requires --split/],
            [['--profile', prof], /require --split/],
            [['--split', '--keep', '*foo*'], /require --profile/],
            [['--split', '--no-default-keep'], /require --profile/],
            [['--split', '--max-chunk-bytes', '4096'], /require --profile/],
            [['--split', '--instrument', '--profile', prof], /--instrument cannot be combined with --profile/],
            [['--split', '--instrument', '--dual-gpu'], /--instrument cannot be combined with --dual-gpu/],
            [['--split', '--profile', prof, '--max-chunk-bytes', '0'], /invalid --max-chunk-bytes: 0/],
            [['--split', '--profile', prof, '--keep='], /--keep needs a non-empty glob pattern/],
            [['--split', '--profile', join(ws.dir, 'missing.prof')], /split profile not found/],
            [['--precompress='], /invalid --precompress/],
            [['--precompress=br,'], /invalid --precompress/],
            [['--precompress=zstd'], /invalid --precompress format: zstd/],
            [['--sw', '--watch'], /--sw cannot be combined with --watch/],
            [['--split', '--instrument', '--sw'], /--sw cannot be combined with --instrument/],
        ];
        for (const [args, pattern] of cases) {
            assert.throws(() => runBuild(ws, args), pattern, `expected ${args.join(' ')} to match ${pattern}`);
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--split --profile forwards repeatable profile/keep/no-default-keep/max-chunk-bytes and fails on hash mismatch (#12814)', () => {
    const ws = makeStubWorkspace();
    try {
        const p1 = join(ws.dir, 'start one.prof');
        const p2 = join(ws.dir, 'start-two.prof');
        writeFileSync(p1, 'def:0\n');
        writeFileSync(p2, 'def:1\n');

        runBuild(ws, [
            '--split',
            '--opt-level', 'none',
            '--profile', p1,
            `--profile=${p2}`,
            '--keep', '*warm_*',
            '--keep=my_app::init*',
            '--no-default-keep',
            '--max-chunk-bytes', '2097152',
        ]);

        const firstCall = readFileSync(join(ws.dir, 'rune-args'), 'utf8').split('---\n')[0].trim().split('\n');
        assert.ok(firstCall.includes('--profile'));
        assert.ok(firstCall.includes(p1), `missing spaced profile path in ${JSON.stringify(firstCall)}`);
        assert.ok(firstCall.includes(p2));
        assert.ok(firstCall.includes('*warm_*'));
        assert.ok(firstCall.includes('my_app::init*'));
        assert.ok(firstCall.includes('--no-default-keep'));
        const maxIdx = firstCall.indexOf('--max-chunk-bytes');
        assert.ok(maxIdx !== -1 && firstCall[maxIdx + 1] === '2097152');

        const bad = join(ws.dir, 'stale.prof');
        writeFileSync(bad, 'BAD_HASH\n');
        assert.throws(
            () => runBuild(ws, ['--split', '--opt-level', 'none', '--profile', bad]),
            /does not match input wasm/,
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--split --instrument builds with relocs, skips wasm-opt/esbuild, keeps lld exports, and exposes window.__runeSplitProfile (#12814)', () => {
    const ws = makeStubWorkspace({ withOptTools: true });
    try {
        runBuild(ws, ['--split', '--instrument']);

        const rustflags = readFileSync(join(ws.dir, 'cargo-rustflags'), 'utf8');
        assert.match(rustflags, /--cfg rune_wasm_split/);
        assert.match(rustflags, /--emit-relocs/);
        assert.match(rustflags, /--no-merge-data-segments/);

        const runeCalls = readFileSync(join(ws.dir, 'rune-args'), 'utf8').split('---\n').filter((s) => s.trim());
        assert.equal(runeCalls.length, 1);
        const args = runeCalls[0].trim().split('\n');
        assert.equal(args[0], 'split');
        assert.equal(args[1], '--instrument');
        assert.ok(args.includes('-o'));

        const bindgenArgs = readFileSync(join(ws.dir, 'bindgen-args'), 'utf8').trim().split('\n');
        assert.ok(bindgenArgs.includes('--keep-lld-exports'));

        assert.equal(existsSync(join(ws.dir, 'wasm-opt-called')), false);
        assert.equal(existsSync(join(ws.dir, 'esbuild-called')), false);
        assert.equal(existsSync(join(ws.out, 'split-manifest.json')), false);
        assert.ok(existsSync(join(ws.out, 'chunk-loader.js')));

        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.match(html, /import \{ captureSplitProfile \} from '\.\/chunk-loader\.js\?v=[0-9a-f]{16}'/);
        assert.match(html, /window\.__runeSplitProfile = \(\) => captureSplitProfile\(mainExports\);/);
        assert.ok(!html.includes('serviceWorker'));
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--split --fast uses web-split-fast profile and skips wasm-opt, esbuild, and Brotli-11 measurement (#12822)', () => {
    const ws = makeStubWorkspace({ withOptTools: true });
    try {
        runBuild(ws, ['--split', '--fast']);

        const cargoArgs = readFileSync(join(ws.dir, 'cargo-args'), 'utf8').trim().split('\n');
        const profIdx = cargoArgs.indexOf('--profile');
        assert.ok(profIdx !== -1 && cargoArgs[profIdx + 1] === 'web-split-fast');
        assert.ok(cargoArgs.includes('profile.web-split-fast.inherits="release"'));
        assert.ok(cargoArgs.includes('profile.web-split-fast.opt-level=1'));
        assert.ok(cargoArgs.includes('profile.web-split-fast.lto="thin"'));
        assert.ok(cargoArgs.includes('profile.web-split-fast.codegen-units=16'));
        assert.ok(cargoArgs.includes('profile.web-split-fast.panic="abort"'));

        assert.equal(existsSync(join(ws.dir, 'wasm-opt-called')), false);
        assert.equal(existsSync(join(ws.dir, 'esbuild-called')), false);
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm')));

        const manifest = JSON.parse(readFileSync(join(ws.out, 'split-manifest.json'), 'utf8'));
        assert.equal(manifest.build_id, 'aaaaaaaaaaaaaaaa');
        assert.equal(manifest.main.brotli_bytes, null);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--split --dev uses web-dev profile and skips wasm-opt, esbuild, and Brotli-11 measurement (#12822)', () => {
    const ws = makeStubWorkspace({ withOptTools: true });
    try {
        runBuild(ws, ['--split', '--dev']);

        const cargoArgs = readFileSync(join(ws.dir, 'cargo-args'), 'utf8').trim().split('\n');
        const profIdx = cargoArgs.indexOf('--profile');
        assert.ok(profIdx !== -1 && cargoArgs[profIdx + 1] === 'web-dev');
        assert.ok(cargoArgs.includes('profile.web-dev.inherits="dev"'));

        assert.equal(existsSync(join(ws.dir, 'wasm-opt-called')), false);
        assert.equal(existsSync(join(ws.dir, 'esbuild-called')), false);
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm')));

        const manifest = JSON.parse(readFileSync(join(ws.out, 'split-manifest.json'), 'utf8'));
        assert.equal(manifest.build_id, 'aaaaaaaaaaaaaaaa');
        assert.equal(manifest.main.brotli_bytes, null);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

function encodeUleb(value) {
    const out = [];
    let v = value >>> 0;
    do {
        let byte = v & 0x7f;
        v >>>= 7;
        if (v !== 0) byte |= 0x80;
        out.push(byte);
    } while (v !== 0);
    return out;
}

function encodeSleb(value) {
    const out = [];
    let v = value | 0;
    let more = true;
    while (more) {
        let byte = v & 0x7f;
        v >>= 7;
        if ((v === 0 && (byte & 0x40) === 0) || (v === -1 && (byte & 0x40) !== 0)) {
            more = false;
        } else {
            byte |= 0x80;
        }
        out.push(byte);
    }
    return out;
}

function encodeStr(str) {
    const bytes = [...Buffer.from(str, 'utf8')];
    return [...encodeUleb(bytes.length), ...bytes];
}

function wasmSection(id, payload) {
    return [id, ...encodeUleb(payload.length), ...payload];
}

function makeColdChunkWasm({ retVal, slot = 1, dataOffset = 16, dataBytes = [0x41, 0x42], extraImportFn = null }) {
    const typeSec = wasmSection(1, [0x01, 0x60, 0x00, 0x01, 0x7f]); // () -> i32
    const imports = [
        [...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 0x01],
        [...encodeStr('m'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 0x02],
    ];
    if (extraImportFn) {
        imports.push([...encodeStr('m'), ...encodeStr(extraImportFn), 0x00, 0x00]);
    }
    const importSec = wasmSection(2, [...encodeUleb(imports.length), ...imports.flat()]);
    const funcSec = wasmSection(3, [0x01, 0x00]);
    const defIdx = extraImportFn ? 1 : 0;
    const elemSec = wasmSection(9, [0x01, 0x00, 0x41, ...encodeSleb(slot), 0x0b, 0x01, ...encodeUleb(defIdx)]);
    const body = [0x00, 0x41, ...encodeSleb(retVal), 0x0b];
    const codeSec = wasmSection(10, [0x01, ...encodeUleb(body.length), ...body]);
    const dataSec = dataBytes.length > 0
        ? wasmSection(11, [0x01, 0x00, 0x41, ...encodeSleb(dataOffset), 0x0b, ...encodeUleb(dataBytes.length), ...dataBytes])
        : [];
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        ...typeSec,
        ...importSec,
        ...funcSec,
        ...elemSec,
        ...codeSec,
        ...dataSec,
    ]);
}

test('web-chunk-loader hotSwap updates a cold chunk in live Table(0) and fails closed on incompatible changes (#12822)', async () => {
    const { createSplitLoader, planChunkHotSwap, readActiveDataRangesFromBytes } = await import('./web-chunk-loader.mjs');
    const mainHash = '1'.repeat(64);
    const settingsV1 = makeColdChunkWasm({ retVal: 11, slot: 1, dataOffset: 16, dataBytes: [0x41, 0x42] });
    const settingsV2 = makeColdChunkWasm({ retVal: 42, slot: 1, dataOffset: 16, dataBytes: [0x43, 0x44] });
    const settingsGrown = makeColdChunkWasm({ retVal: 99, slot: 1, dataOffset: 16, dataBytes: [0x43, 0x44, 0x45] });
    const settingsBadSlot = makeColdChunkWasm({ retVal: 99, slot: 5, dataOffset: 16, dataBytes: [0x43, 0x44] });
    const settingsMissingImp = makeColdChunkWasm({ retVal: 99, slot: 1, dataOffset: 16, dataBytes: [0x43, 0x44], extraImportFn: 'missing_fn' });
    const aboutV1 = makeColdChunkWasm({ retVal: 7, slot: 0, dataBytes: [] });
    const aboutV2 = makeColdChunkWasm({ retVal: 8, slot: 0, dataBytes: [] });

    assert.deepEqual(readActiveDataRangesFromBytes(settingsV1), [{ memory: 0, start: 16, end: 18 }]);

    const files = new Map([
        ['settings.111111111111.wasm', settingsV1],
        ['settings.222222222222.wasm', settingsV2],
        ['settings.333333333333.wasm', settingsGrown],
        ['settings.444444444444.wasm', settingsBadSlot],
        ['settings.555555555555.wasm', settingsMissingImp],
        ['about.111111111111.wasm', aboutV1],
        ['about.222222222222.wasm', aboutV2],
    ]);
    const fetched = [];
    const fetchMock = async (url) => {
        const clean = String(url).split('?')[0].split('/').pop();
        fetched.push(clean);
        const bytes = files.get(clean);
        if (!bytes) return { ok: false, status: 404 };
        return {
            ok: true,
            status: 200,
            headers: { get: () => 'application/wasm' },
            arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
        };
    };

    const makeManifest = (buildId, settingsFile, settingsHash, aboutFile = 'about.111111111111.wasm', aboutHash = 'a'.repeat(64), overrides = {}) => ({
        build_id: buildId,
        main: { file: 'app_bg.wasm', hash: overrides.mainHash ?? mainHash, raw_bytes: 64, brotli_bytes: null },
        shared: overrides.shared ?? null,
        chunks: overrides.chunks ?? [
            {
                name: 'settings',
                file: settingsFile,
                hash: settingsHash,
                raw_bytes: files.get(settingsFile).byteLength,
                brotli_bytes: null,
                imports: overrides.settingsImports ?? [],
                split_points: overrides.settingsPoints ?? ['settings'],
            },
            {
                name: 'about',
                file: aboutFile,
                hash: aboutHash,
                raw_bytes: files.get(aboutFile).byteLength,
                brotli_bytes: null,
                imports: [],
                split_points: ['about'],
            },
        ],
    });

    const m1 = makeManifest('aaaaaaaaaaaaaaaa', 'settings.111111111111.wasm', '2'.repeat(64));
    const m2 = makeManifest('bbbbbbbbbbbbbbbb', 'settings.222222222222.wasm', '3'.repeat(64), 'about.222222222222.wasm', 'b'.repeat(64));

    assert.deepEqual(planChunkHotSwap(m1, m2), { ok: true, changed: ['settings', 'about'] });
    assert.equal(planChunkHotSwap(m1, makeManifest('cccccccccccccccc', 'settings.222222222222.wasm', '3'.repeat(64), undefined, undefined, { mainHash: 'f'.repeat(64) })).reason, 'main-changed');
    assert.equal(planChunkHotSwap(m1, makeManifest('cccccccccccccccc', 'settings.222222222222.wasm', '3'.repeat(64), undefined, undefined, { shared: { name: 'shared', file: 'shared.111111111111.wasm', hash: '9'.repeat(64) } })).reason, 'shared-changed');
    assert.equal(planChunkHotSwap(m1, makeManifest('cccccccccccccccc', 'settings.222222222222.wasm', '3'.repeat(64), undefined, undefined, { settingsImports: ['shared'] })).reason, 'imports-changed');
    assert.equal(planChunkHotSwap(m1, makeManifest('cccccccccccccccc', 'settings.222222222222.wasm', '3'.repeat(64), undefined, undefined, { settingsPoints: ['settings_v2'] })).reason, 'split-points-changed');
    assert.equal(planChunkHotSwap(m1, makeManifest('cccccccccccccccc', 'settings.222222222222.wasm', '3'.repeat(64), undefined, undefined, { chunks: [m1.chunks[1], m1.chunks[0]] })).reason, 'chunk-list-changed');

    const memory = new WebAssembly.Memory({ initial: 1 });
    const memView = new Uint8Array(memory.buffer);
    memView[0] = 0x77; // Simulated live in-memory app state.
    const table = new WebAssembly.Table({ initial: 2, element: 'anyfunc' });
    const fakeGlobal = {};

    const loader = createSplitLoader({
        manifest: m1,
        mainBuildId: 'aaaaaaaaaaaaaaaa',
        baseUrl: 'https://example.test/',
        fetch: fetchMock,
        global: fakeGlobal,
    });
    loader.bindMain({ memory, __indirect_function_table: table }, { mainBuildId: 'aaaaaaaaaaaaaaaa' });

    await loader.load('settings');
    assert.equal(table.get(1)(), 11);
    assert.deepEqual([...memView.slice(16, 18)], [0x41, 0x42]);
    assert.equal(fakeGlobal.__runeBuildId, 'aaaaaaaaaaaaaaaa');

    // Incompatible Wasm-level changes fail closed without mutating Table(0) or memory.
    const grownRes = await loader.hotSwap(makeManifest('cccccccccccccccc', 'settings.333333333333.wasm', '4'.repeat(64)));
    assert.deepEqual({ swapped: grownRes.swapped, reason: grownRes.reason }, { swapped: false, reason: 'memory-layout-changed' });
    assert.equal(table.get(1)(), 11);
    assert.equal(memView[18], 0);

    const slotRes = await loader.hotSwap(makeManifest('dddddddddddddddd', 'settings.444444444444.wasm', '5'.repeat(64)));
    assert.deepEqual({ swapped: slotRes.swapped, reason: slotRes.reason }, { swapped: false, reason: 'table-layout-changed' });
    assert.equal(table.get(1)(), 11);

    const impRes = await loader.hotSwap(makeManifest('eeeeeeeeeeeeeeee', 'settings.555555555555.wasm', '6'.repeat(64)));
    assert.deepEqual({ swapped: impRes.swapped, reason: impRes.reason }, { swapped: false, reason: 'imports-changed' });
    assert.equal(table.get(1)(), 11);
    assert.equal(fakeGlobal.__runeBuildId, 'aaaaaaaaaaaaaaaa');

    // Compatible cold-chunk swap updates loaded `settings` in place and defers unloaded `about`.
    fetched.length = 0;
    const okRes = await loader.hotSwap(m2, { cacheBust: 'rev2' });
    assert.deepEqual(okRes, {
        swapped: true,
        chunks: ['settings'],
        updated: ['settings', 'about'],
        buildId: 'bbbbbbbbbbbbbbbb',
    });
    assert.deepEqual(fetched, ['settings.222222222222.wasm']);
    assert.equal(table.get(1)(), 42);
    assert.deepEqual([...memView.slice(16, 18)], [0x43, 0x44]);
    assert.equal(memView[0], 0x77, 'live app state in main memory must stay untouched');
    assert.equal(fakeGlobal.__runeBuildId, 'bbbbbbbbbbbbbbbb');

    // Subsequent lazy load of `about` picks up the refreshed v2 chunk under the new build_id.
    const aboutLoaded = await loader.load('about');
    assert.equal(aboutLoaded.buildId, 'bbbbbbbbbbbbbbbb');
    assert.equal(table.get(0)(), 8);
    loader.destroy();
});

test('--precompress writes matching .br/.gz siblings, records encodings in assets.json, and prunes with --keep-releases (#12817)', () => {
    const ws = makeStubWorkspace({ largeJs: true, withSnippet: true });
    try {
        writeFileSync(ws.revFile, 'a');
        runBuild(ws, ['--split', '--opt-level', 'none', '--immutable', '--keep-releases', '1', '--precompress']);

        const manifest = JSON.parse(readFileSync(join(ws.out, 'split-manifest.json'), 'utf8'));
        const mainRaw = readFileSync(join(ws.out, 'app_bg.wasm'));
        const mainBr = readFileSync(join(ws.out, 'app_bg.wasm.br'));
        const mainGz = readFileSync(join(ws.out, 'app_bg.wasm.gz'));
        const expectedBr = brotliCompressSync(mainRaw, { params: { [zlibConstants.BROTLI_PARAM_QUALITY]: 11 } });
        assert.equal(mainBr.length, expectedBr.length);
        assert.equal(mainBr.length, manifest.main.brotli_bytes, '.wasm.br must match reported brotli_bytes');
        assert.deepEqual(brotliDecompressSync(mainBr), mainRaw);
        assert.deepEqual(gunzipSync(mainGz), mainRaw);

        // Large app.js is compressed; tiny split-manifest.json (< 1024 B) is skipped.
        assert.ok(existsSync(join(ws.out, 'app.js.br')));
        assert.ok(existsSync(join(ws.out, 'app.js.gz')));
        assert.equal(existsSync(join(ws.out, 'split-manifest.json.br')), false);
        assert.equal(existsSync(join(ws.out, 'assets.json.br')), false);

        // Hashed --immutable entry copies also receive .br/.gz siblings.
        const wasmHashA = sha256_16(join(ws.out, 'app_bg.wasm'));
        const hashedWasmA = `app_bg.${wasmHashA}.wasm`;
        assert.ok(existsSync(join(ws.out, `${hashedWasmA}.br`)));
        assert.ok(existsSync(join(ws.out, `${hashedWasmA}.gz`)));
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm.br')));
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm.gz')));

        // assets.json attaches encodings onto parent entries without listing .br/.gz as separate files.
        const assets = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.equal(assets.files.some((f) => f.path.endsWith('.br') || f.path.endsWith('.gz')), false);
        const mainEntry = assets.files.find((f) => f.path === 'app_bg.wasm');
        assert.deepEqual(mainEntry.encodings.br, {
            path: 'app_bg.wasm.br',
            bytes: mainBr.length,
            sha256: sha256(mainBr),
        });
        assert.deepEqual(mainEntry.encodings.gz, {
            path: 'app_bg.wasm.gz',
            bytes: mainGz.length,
            sha256: sha256(mainGz),
        });

        // Release B keeps release A + its .br/.gz siblings.
        writeFileSync(ws.revFile, 'b');
        runBuild(ws, ['--split', '--opt-level', 'none', '--immutable', '--keep-releases', '1', '--precompress']);
        const wasmHashB = sha256_16(join(ws.out, 'app_bg.wasm'));
        assert.notEqual(wasmHashA, wasmHashB);
        assert.ok(existsSync(join(ws.out, `${hashedWasmA}.br`)), 'release A .br must stay retained');
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm.gz')), 'release A chunk .gz must stay retained');

        // Release C ages out release A and all of release A's .br/.gz siblings.
        writeFileSync(ws.revFile, 'c');
        runBuild(ws, ['--split', '--opt-level', 'none', '--immutable', '--keep-releases', '1', '--precompress=gz']);
        assert.equal(existsSync(join(ws.out, hashedWasmA)), false);
        assert.equal(existsSync(join(ws.out, `${hashedWasmA}.br`)), false, 'release A .br must be pruned with release A');
        assert.equal(existsSync(join(ws.out, `${hashedWasmA}.gz`)), false, 'release A .gz must be pruned with release A');
        assert.equal(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm.br')), false);
        assert.ok(existsSync(join(ws.out, `app_bg.${wasmHashB}.wasm.br`)), 'release B .br stays retained');
        // --precompress=gz omits .br on the new release C and prunes unhashed app_bg.wasm.br.
        assert.equal(existsSync(join(ws.out, 'app_bg.wasm.br')), false);
        assert.ok(existsSync(join(ws.out, 'app_bg.wasm.gz')));
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

function createFakeSwEnv(swSource, outDir, scope = 'https://app.example/sub/') {
    const listeners = new Map();
    const cacheStores = new Map();
    cacheStores.set('rune-web-0000000000000000', new Map([['old', 'v']]));
    cacheStores.set('unrelated-cache', new Map([['keep', 'v']]));
    let online = true;
    let skipWaitingCalls = 0;
    let claimCalls = 0;
    const fetchLog = [];

    const makeResponse = (body, status = 200) => ({
        ok: status >= 200 && status < 300,
        status,
        body,
        clone() { return makeResponse(body, status); },
    });

    const keyOf = (req) => (typeof req === 'string' ? req : req.url);
    const caches = {
        async open(name) {
            if (!cacheStores.has(name)) cacheStores.set(name, new Map());
            const store = cacheStores.get(name);
            return {
                async put(req, res) { store.set(keyOf(req), res); },
                async match(req) { return store.get(keyOf(req)); },
            };
        },
        async keys() { return Array.from(cacheStores.keys()); },
        async delete(name) { return cacheStores.delete(name); },
    };

    const selfObj = {
        location: { href: `${scope}sw.js`, origin: new URL(scope).origin },
        registration: { scope },
        clients: { async claim() { claimCalls++; } },
        skipWaiting() { skipWaitingCalls++; },
        addEventListener(type, fn) { listeners.set(type, fn); },
    };

    const fetchFn = async (input, init = {}) => {
        const url = keyOf(input);
        fetchLog.push({ url, cache: init.cache ?? null });
        if (!online) throw new TypeError('Failed to fetch (offline)');
        const u = new URL(url);
        const rel = u.pathname.slice(new URL(scope).pathname.length) || 'index.html';
        const full = join(outDir, rel);
        if (!existsSync(full)) return makeResponse('', 404);
        return makeResponse(readFileSync(full));
    };

    vm.runInNewContext(swSource, {
        self: selfObj,
        caches,
        fetch: fetchFn,
        URL,
        Set,
        Promise,
        Error,
    });

    const dispatchWait = async (type) => {
        const promises = [];
        listeners.get(type)({ waitUntil: (p) => promises.push(p) });
        await Promise.all(promises);
    };

    const dispatchFetch = async (url, { method = 'GET', mode = 'cors' } = {}) => {
        let responded = null;
        listeners.get('fetch')({
            request: { url, method, mode },
            respondWith: (p) => { responded = p; },
        });
        return responded === null ? null : await responded;
    };

    return {
        scope,
        cacheStores,
        fetchLog,
        setOnline: (v) => { online = v; },
        get skipWaitingCalls() { return skipWaitingCalls; },
        get claimCalls() { return claimCalls; },
        install: () => dispatchWait('install'),
        activate: () => dispatchWait('activate'),
        message: (data) => listeners.get('message')({ data }),
        fetch: dispatchFetch,
    };
}

test('--sw generates a working precache service worker, registers it, and guards custom sw.js (#12817)', async () => {
    const ws = makeStubWorkspace({ withSnippet: true });
    try {
        // Custom untracked sw.js is never overwritten.
        mkdirSync(ws.out, { recursive: true });
        writeFileSync(join(ws.out, 'sw.js'), '// my custom worker\n');
        assert.throws(
            () => runBuild(ws, ['--split', '--opt-level', 'none', '--sw']),
            /refusing to overwrite existing custom .*sw\.js/,
        );
        rmSync(join(ws.out, 'sw.js'));

        runBuild(ws, ['--split', '--opt-level', 'none', '--immutable', '--precompress', '--sw']);
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.match(html, /navigator\.serviceWorker\.register\('\.\/sw\.js', \{ updateViaCache: 'none' \}\)/);

        const swSrc = readFileSync(join(ws.out, 'sw.js'), 'utf8');
        const env = createFakeSwEnv(swSrc, ws.out);

        await env.install();
        assert.equal(env.skipWaitingCalls, 0, 'install must wait for SKIP_WAITING so watchServiceWorkerUpdate fires');

        // applyServiceWorkerUpdate posts { type: 'SKIP_WAITING' }.
        env.message({ type: 'OTHER' });
        assert.equal(env.skipWaitingCalls, 0);
        env.message({ type: 'SKIP_WAITING' });
        assert.equal(env.skipWaitingCalls, 1);

        await env.activate();
        assert.equal(env.claimCalls, 1);
        assert.equal(env.cacheStores.has('rune-web-0000000000000000'), false, 'old rune-web-* cache must be deleted');
        assert.equal(env.cacheStores.has('unrelated-cache'), true, 'unrelated cache must be preserved');

        // Online: index.html and split-manifest.json revalidate with cache: 'no-cache'.
        env.fetchLog.length = 0;
        const navOnline = await env.fetch(env.scope, { mode: 'navigate' });
        assert.equal(navOnline.ok, true);
        assert.equal(env.fetchLog.at(-1).cache, 'no-cache');

        const manHash = sha256_16(join(ws.out, 'split-manifest.json'));
        const manOnline = await env.fetch(`${env.scope}split-manifest.${manHash}.json`);
        assert.equal(manOnline.ok, true);
        assert.equal(env.fetchLog.at(-1).cache, 'no-cache');

        // Online: chunk is fetched once and cached.
        const chunkUrl = `${env.scope}settings.aaaaaaaaaaaa.wasm`;
        const chunkOnline = await env.fetch(chunkUrl);
        assert.equal(chunkOnline.ok, true);

        // Offline: navigation, hashed main/loader/manifest, snippet, and previously fetched chunk all succeed.
        env.setOnline(false);
        env.fetchLog.length = 0;
        const jsHash = sha256_16(join(ws.out, 'app.js'));
        const wasmHash = sha256_16(join(ws.out, 'app_bg.wasm'));
        const loaderHash = sha256_16(join(ws.out, 'chunk-loader.js'));

        assert.equal((await env.fetch(env.scope, { mode: 'navigate' })).ok, true);
        assert.equal((await env.fetch(`${env.scope}app.${jsHash}.js`)).ok, true);
        assert.equal((await env.fetch(`${env.scope}app_bg.${wasmHash}.wasm`)).ok, true);
        assert.equal((await env.fetch(`${env.scope}chunk-loader.${loaderHash}.js`)).ok, true);
        assert.equal((await env.fetch(`${env.scope}split-manifest.${manHash}.json`)).ok, true);
        assert.equal((await env.fetch(chunkUrl)).ok, true);

        // sw.js and cross-origin requests are not intercepted.
        assert.equal(await env.fetch(`${env.scope}sw.js`), null);
        assert.equal(await env.fetch('https://other.example/app.js'), null);
        assert.equal(await env.fetch(`${env.scope}app.${jsHash}.js`, { method: 'POST' }), null);

        // Non-immutable --sw precaches ?v=<hash16> URLs and leaves different ?v= unintercepted.
        const out2 = join(ws.dir, 'out2');
        execFileSync('bash', [SCRIPT, 'demo', '--split', '--opt-level', 'none', '--sw', '--out', out2], {
            cwd: ws.dir,
            env: ws.env,
            stdio: 'pipe',
        });
        const env2 = createFakeSwEnv(readFileSync(join(out2, 'sw.js'), 'utf8'), out2);
        await env2.install();
        env2.setOnline(false);
        const jsHash2 = sha256_16(join(out2, 'app.js'));
        assert.equal((await env2.fetch(`${env2.scope}app.js?v=${jsHash2}`)).ok, true);
        assert.equal(await env2.fetch(`${env2.scope}app.js?v=ffffffffffffffff`), null);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-build --split patches __wbg_finalize_init to bind splitLoader before __wbindgen_start so cold start functions load synchronously (#14096)', async () => {
    const ws = makeStubWorkspace();
    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do {
            let b = v & 0x7f;
            v >>>= 7;
            if (v) b |= 0x80;
            out.push(b);
        } while (v);
        return out;
    };
    const encodeStr = (s) => {
        const bytes = [...new TextEncoder().encode(s)];
        return [...encodeU32(bytes.length), ...bytes];
    };
    const encodeSec = (id, payload) => [id, ...encodeU32(payload.length), ...payload];
    const encodeCustom = (name, text) =>
        encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);

    const buildId = '0123456789abcdef';
    const mainWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [
            3,
            0x60, 0, 1, 0x7f,
            0x60, 2, 0x7f, 0x7f, 0,
            0x60, 0, 0,
        ]),
        ...encodeSec(3, [4, 0, 0, 2, 0]),
        ...encodeSec(4, [1, 0x70, 0x00, 4]),
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(6, [1, 0x7f, 0x01, 0x41, 0x00, 0x0b]),
        ...encodeSec(7, [
            5,
            ...encodeStr('memory'), 0x02, 0,
            ...encodeStr('__indirect_function_table'), 0x01, 0,
            ...encodeStr('__rune_split_loader_slot'), 0x00, 1,
            ...encodeStr('__wbindgen_start'), 0x00, 2,
            ...encodeStr('get_result'), 0x00, 3,
        ]),
        ...encodeSec(9, [1, 0x00, 0x41, 2, 0x0b, 1, 0]),
        ...encodeSec(10, [
            4,
            16, 0, 0x41, 0, 0x41, 2, 0x41, 3, 0x11, 1, 0, 0x41, 2, 0x11, 0, 0, 0x0b,
            4, 0, 0x41, 3, 0x0b,
            9, 0, 0x41, 2, 0x11, 0, 0, 0x24, 0, 0x0b,
            4, 0, 0x23, 0, 0x0b,
        ]),
        ...encodeCustom('rune_build_id', buildId),
    ]);
    const coldWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [
            1,
            ...encodeStr('m'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 3,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(9, [1, 0x00, 0x41, 2, 0x0b, 1, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, 57, 0x0b]),
    ]);

    try {
        // Override stub wasm-bindgen to emit realistic wasm-bindgen 0.2.129 --target web JS.
        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        const emitBindgen = (finalizeBody) => {
            writeFileSync(bindgenPath, `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=
out_name=
in_wasm=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        --target) shift 2 ;;
        --*) shift ;;
        *) in_wasm=$1; shift ;;
    esac
done
mkdir -p "$out_dir"
cat <<'JS' > "$out_dir/\${out_name}.js"
let wasmModule, wasmInstance, wasm;
let cachedDataViewMemory0 = null;
function __wbg_finalize_init(instance, module) {
${finalizeBody}
}
export function initSync(module) {
    if (wasm !== undefined) return wasm;
    if (Object.getPrototypeOf(module) === Object.prototype) ({ module } = module);
    if (!(module instanceof WebAssembly.Module)) module = new WebAssembly.Module(module);
    const instance = new WebAssembly.Instance(module, {});
    return __wbg_finalize_init(instance, module);
}
export default async function __wbg_init(module_or_path) {
    if (wasm !== undefined) return wasm;
    if (typeof module_or_path !== 'undefined' && Object.getPrototypeOf(module_or_path) === Object.prototype) {
        ({ module_or_path } = module_or_path);
    }
    const module = module_or_path instanceof WebAssembly.Module
        ? module_or_path
        : await WebAssembly.compile(module_or_path);
    const instance = await WebAssembly.instantiate(module, {});
    return __wbg_finalize_init(instance, module);
}
JS
cp "$in_wasm" "$out_dir/\${out_name}_bg.wasm"
`);
            chmodSync(bindgenPath, 0o755);
        };

        // 1. Standard multi-line __wbg_finalize_init calling wasm.__wbindgen_start().
        emitBindgen(`    wasm = instance.exports;
    wasmModule = module;
    wasmInstance = instance;
    cachedDataViewMemory0 = null;
    wasm.__wbindgen_start();
    return wasm;`);

        const nonSplitOut = join(ws.dir, 'out-nonsplit');
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--opt-level', 'none', '--out', nonSplitOut], {
            cwd: ws.dir,
            env: ws.env,
            stdio: 'pipe',
        });
        const nonSplitJs = readFileSync(join(nonSplitOut, 'app.js'), 'utf8');
        assert.equal(nonSplitJs.includes('__runeSplitBindMain'), false, 'non-split builds must not inject __runeSplitBindMain');

        runBuild(ws, ['--split', '--opt-level', 'none']);
        const patchedJs = readFileSync(join(ws.out, 'app.js'), 'utf8');
        const bindIdx = patchedJs.indexOf('__runeBindMain(wasm, module)');
        const startIdx = patchedJs.indexOf('wasm.__wbindgen_start()');
        assert.ok(bindIdx !== -1, 'split build app.js must call __runeSplitBindMain(wasm, module)');
        assert.ok(patchedJs.includes('globalThis.window.__runeSplitBindMain'), 'split hook must check globalThis.window.__runeSplitBindMain first to match resolveGlobal()');
        assert.ok(startIdx !== -1 && bindIdx < startIdx, '__runeSplitBindMain must run before wasm.__wbindgen_start()');

        const { createSplitLoader } = await import(`${pathToFileURL(join(ws.out, 'chunk-loader.js')).href}?t=${Date.now()}`);
        const appMod = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=${Date.now()}-async`);
        const manifest = {
            build_id: buildId,
            main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: mainWasm.length, brotli_bytes: null },
            shared: null,
            chunks: [{
                name: 'cold-0',
                file: 'cold-0.cccccccccccc.wasm',
                hash: 'c'.repeat(64),
                sha256: sha256(coldWasm),
                raw_bytes: coldWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            }],
        };
        const mainModule = new WebAssembly.Module(mainWasm);
        const makeLoader = () => createSplitLoader({
            manifest,
            baseUrl: 'https://example.test/app',
            syncFetch: (url) => (url.endsWith('cold-0.cccccccccccc.wasm')
                ? { ok: true, status: 200, bytes: coldWasm }
                : { ok: false, status: 404, bytes: null }),
        });
        const splitLoader = makeLoader();
        try {
            // Exact index.html / bootRune() ordering: await init() then bindMain().
            const mainExports = await appMod.default({ module_or_path: mainModule });
            splitLoader.bindMain(mainExports, { mainModule });
            assert.equal(mainExports.get_result(), 57);
            assert.equal(splitLoader.syncLoads().length, 1);
            assert.equal(splitLoader.syncLoads()[0].chunk, 'cold-0');

            // releaseInstance + initSync also binds before __wbindgen_start().
            appMod.releaseInstance();
            splitLoader.reset();
            const syncExports = appMod.initSync({ module: mainModule });
            assert.equal(syncExports.get_result(), 57);
            assert.equal(splitLoader.syncLoads().length, 1);
        } finally {
            splitLoader.destroy();
        }

        // Distinct globalThis.window !== globalThis (e.g. JSDOM / VM harness) resolves window.__runeSplitBindMain.
        const hadWindow = Object.prototype.hasOwnProperty.call(globalThis, 'window');
        const origWindow = globalThis.window;
        const distinctWindow = {};
        globalThis.window = distinctWindow;
        const winLoader = makeLoader();
        try {
            assert.equal(typeof distinctWindow.__runeSplitBindMain, 'function');
            assert.equal('__runeSplitBindMain' in globalThis, false);
            appMod.releaseInstance();
            const winExports = await appMod.default({ module_or_path: mainModule });
            assert.equal(winExports.get_result(), 57);
            assert.equal(winLoader.syncLoads().length, 1);
        } finally {
            winLoader.destroy();
            if (hadWindow) {
                globalThis.window = origWindow;
            } else {
                delete globalThis.window;
            }
        }

        // 2. Single-line block comment, single-line conditional, braced conditional, and no-start layouts.
        const runVariant = async (name, finalizeBody, expectRunsStart = true) => {
            emitBindgen(finalizeBody);
            const variantOut = join(ws.dir, `out-${name}`);
            execFileSync('bash', [SCRIPT, 'demo', '--split', '--no-html', '--opt-level', 'none', '--out', variantOut], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            });
            const js = readFileSync(join(variantOut, 'app.js'), 'utf8');
            const vAssign = js.indexOf('wasm = instance.exports;');
            const vBind = js.indexOf('__runeBindMain(wasm, module)');
            assert.ok(vAssign !== -1 && vBind !== -1 && vAssign < vBind, `${name}: bind must run after wasm = instance.exports`);
            if (expectRunsStart) {
                const vStart = js.indexOf('wasm.__wbindgen_start()');
                assert.ok(vStart !== -1 && vBind < vStart, `${name}: bind must run before wasm.__wbindgen_start()`);
                const vMod = await import(`${pathToFileURL(join(variantOut, 'app.js')).href}?t=${Date.now()}-${name}`);
                const vLoader = makeLoader();
                try {
                    const vExports = await vMod.default({ module_or_path: mainModule });
                    assert.equal(vExports.get_result(), 57, `${name}: cold start chunk must load synchronously`);
                    assert.equal(vLoader.syncLoads().length, 1);
                } finally {
                    vLoader.destroy();
                }
            } else {
                const vRet = js.indexOf('return wasm;');
                assert.ok(vRet !== -1 && vBind < vRet, `${name}: bind must run before return wasm`);
            }
        };

        await runVariant(
            'single-block-comment',
            `wasm = instance.exports; /* c */ wasm.__wbindgen_start(); return wasm;`,
        );
        await runVariant(
            'single-conditional',
            `wasm = instance.exports; if (wasm.__wbindgen_start) wasm.__wbindgen_start(); return wasm;`,
        );
        await runVariant(
            'braced-conditional',
            `    wasm = instance.exports;\n    wasmModule = module;\n    if (typeof wasm.__wbindgen_start === 'function') {\n        wasm.__wbindgen_start();\n    }\n    return wasm;`,
        );
        await runVariant(
            'nostart',
            `    wasm = instance.exports;\n    wasmModule = module;\n    return wasm;`,
            false,
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});
