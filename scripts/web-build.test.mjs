import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const SCRIPT = resolve(fileURLToPath(new URL('./web-build.sh', import.meta.url)));

function makeStubWorkspace({ packageFeatures } = {}) {
    const dir = mkdtempSync(join(tmpdir(), 'rune-web-build-test-'));
    const bin = join(dir, 'bin');
    const target = join(dir, 'target');
    const out = join(dir, 'out');
    mkdirSync(bin, { recursive: true });
    mkdirSync(target, { recursive: true });

    writeFileSync(
        join(dir, 'Cargo.lock'),
        '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n',
    );
    writeFileSync(
        join(dir, 'Cargo.toml'),
        '[package]\nname = "demo"\nversion = "0.1.0"\n',
    );

    const meta = JSON.stringify({
        workspace_root: dir,
        target_directory: target,
        packages: [
            {
                name: 'demo',
                manifest_path: join(dir, 'Cargo.toml'),
                dependencies: [],
                ...(packageFeatures ? { features: packageFeatures } : {}),
                targets: [
                    {
                        name: 'demo',
                        kind: ['cdylib'],
                        crate_types: ['cdylib'],
                    },
                ],
            },
        ],
    });

    const cargoPath = join(bin, 'cargo');
    writeFileSync(
        cargoPath,
        `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" ]]; then
    cat <<'JSON'
${meta}
JSON
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then
    printf '%s\\n' "$@" >> "${join(dir, 'cargo-args')}"
    printf -- '---\\n' >> "${join(dir, 'cargo-args')}"
    profile=release
    for ((i = 1; i <= $#; i++)); do
        if [[ "\${!i}" == "--profile" ]]; then
            next=$((i + 1))
            profile="\${!next}"
        fi
    done
    artifact_dir="${target}/wasm32-unknown-unknown/\${profile}"
    mkdir -p "$artifact_dir"
    printf '\\0asm\\1\\0\\0\\0' > "$artifact_dir/demo.wasm"
    : > "$artifact_dir/demo.d"
    exit 0
fi
echo "unexpected cargo args: $*" >&2
exit 1
`,
    );
    chmodSync(cargoPath, 0o755);

    const bindgenPath = join(bin, 'wasm-bindgen');
    writeFileSync(
        bindgenPath,
        `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then
    echo "wasm-bindgen 0.2.129"
    exit 0
fi
out_dir=
out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
if [[ "$out_name" == "app-webgl" ]]; then
    printf '\\0asm\\1\\0\\0\\0webgl-extra-bytes' > "$out_dir/\${out_name}_bg.wasm"
else
    printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
fi
`,
    );
    chmodSync(bindgenPath, 0o755);

    return {
        dir,
        out,
        env: {
            ...process.env,
            CARGO: cargoPath,
            PATH: `${bin}:${process.env.PATH ?? ''}`,
        },
    };
}

function extractModuleScript(html) {
    const match = html.match(/<script type="module">\s*([\s\S]*?)\s*<\/script>/);
    assert.ok(match, 'generated index.html must contain a <script type="module"> block');
    return match[1];
}

async function runGeneratedScript(html, { navigator, init, dynamicImport }) {
    const raw = extractModuleScript(html);
    const body = raw
        .replace(/^\s*import\s+init\s+from\s+['"]\.\/app\.js['"];\s*/m, '')
        .replace(/\bimport\(/g, '__dynamicImport(');

    let removed = false;
    const status = {
        textContent: 'Loading…',
        remove() {
            removed = true;
        },
    };
    const errors = [];
    const document = {
        querySelector(selector) {
            return selector === '#status' && !removed ? status : null;
        },
    };
    const consoleMock = {
        error(err) {
            errors.push(err);
        },
    };

    const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
    const fn = new AsyncFunction('navigator', 'document', 'console', 'init', '__dynamicImport', body);
    await fn(navigator, document, consoleMock, init, dynamicImport);
    return { removed, statusText: status.textContent, errors };
}

test('generated index.html starts wasm without navigator.gpu so WebGL2 and CPU-first fallbacks can run', async () => {
    const ws = makeStubWorkspace();
    try {
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');

        // Defaults that must stay intact (including WCAG 1.4.4 zoom, 2.4.7 focus, 3.1.1 lang, 4.1.3 live status).
        assert.ok(html.includes('<!-- generated by rune web-build.sh: delete this line to keep your own edits -->'));
        assert.ok(html.includes('<html lang="en">'));
        assert.ok(html.includes('<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">'));
        assert.ok(!html.includes('user-scalable=no'), 'viewport must not disable pinch-zoom (WCAG 1.4.4)');
        assert.ok(!html.includes('maximum-scale=1'), 'viewport must not cap zoom scale (WCAG 1.4.4)');
        assert.ok(html.includes('touch-action:pinch-zoom'), 'body must permit pinch-zoom (WCAG 1.4.4)');
        assert.ok(!html.includes('touch-action:none'), 'body must not block pinch-zoom with touch-action:none');
        assert.ok(html.includes(':focus-visible'), 'fallback document must define :focus-visible outline');
        assert.ok(html.includes('<main id="status" aria-live="polite">'), 'loading status must sit in a polite <main> landmark');
        assert.ok(html.includes('<meta name="color-scheme" content="light dark">'));

        // Missing navigator.gpu (Firefox without WebGPU, Chrome on blocklisted GPU, insecure origin):
        // must still call init() instead of throwing before wasm starts.
        let calls = 0;
        const noGpu = await runGeneratedScript(html, {
            navigator: {},
            init: async () => { calls += 1; },
        });
        assert.equal(calls, 1, 'init() must run when navigator.gpu is absent');
        assert.equal(noGpu.removed, true, '#status must be removed after init() resolves');
        assert.deepEqual(noGpu.errors, []);

        // Present navigator.gpu continues to work the same way.
        calls = 0;
        const withGpu = await runGeneratedScript(html, {
            navigator: { gpu: {} },
            init: async () => { calls += 1; },
        });
        assert.equal(calls, 1);
        assert.equal(withGpu.removed, true);
        assert.deepEqual(withGpu.errors, []);

        // Errors thrown by init() are still shown in #status and logged to console.error.
        const failed = await runGeneratedScript(html, {
            navigator: {},
            init: async () => { throw new Error('wasm init failed'); },
        });
        assert.equal(failed.removed, false);
        assert.equal(failed.statusText, 'Error: wasm init failed');
        assert.equal(failed.errors.length, 1);

        // Default single-binary builds must not emit dual-GPU artifacts.
        assert.equal(existsSync(join(ws.out, 'app-webgl.js')), false);
        assert.equal(existsSync(join(ws.out, 'app-webgl_bg.wasm')), false);
        assert.equal(existsSync(join(ws.out, 'loader.js')), false);

        // Existing custom index.html without the generated-by marker is preserved.
        const custom = '<!doctype html><title>Custom</title>';
        writeFileSync(join(ws.out, 'index.html'), custom);
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(readFileSync(join(ws.out, 'index.html'), 'utf8'), custom);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--dual-gpu builds slim WebGPU and WebGL2 fallback variants with loader.js and reports both sizes', () => {
    const ws = makeStubWorkspace();
    try {
        const stdout = execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.ok(existsSync(join(ws.out, 'app.js')));
        assert.ok(existsSync(join(ws.out, 'app_bg.wasm')));
        assert.ok(existsSync(join(ws.out, 'app-webgl.js')));
        assert.ok(existsSync(join(ws.out, 'app-webgl_bg.wasm')));
        assert.ok(existsSync(join(ws.out, 'loader.js')));

        const invocations = readFileSync(join(ws.dir, 'cargo-args'), 'utf8')
            .trim()
            .split('---')
            .map((chunk) => chunk.trim().split('\n').filter(Boolean))
            .filter((args) => args.length > 0);
        assert.equal(invocations.length, 2, 'dual-gpu must run cargo build twice');
        assert.ok(!invocations[0].includes('--features'), 'primary WebGPU build must omit webgl feature');
        const featIdx = invocations[1].indexOf('--features');
        assert.ok(featIdx >= 0 && invocations[1][featIdx + 1] === 'rune/webgl');

        assert.match(stdout, /webgpu\s+.*app_bg\.wasm:.*bytes raw,.*bytes gzip/);
        assert.match(stdout, /webgl\s+.*app-webgl_bg\.wasm:.*bytes raw,.*bytes gzip \(\+/);

        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(html.includes("import { bootRune } from './loader.js';"));
        assert.ok(html.includes('await bootRune();'));
        assert.ok(html.includes('touch-action:pinch-zoom'));
        assert.ok(html.includes(':focus-visible'));

        // Passing the WebGL feature in --features alongside --dual-gpu fails fast so WebGPU stays slim.
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--features', 'rune/webgl', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            }),
            /omit 'rune\/webgl' from --features/,
        );

        // Glob metacharacters in --features must never expand against workspace filenames (e.g. a file named 'webgl').
        writeFileSync(join(ws.dir, 'webgl'), '');
        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--features', '*', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            stdio: 'pipe',
        });
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--dual-gpu prefers package webgl feature and supports --split-webgl, --webgl-feature, and --no-html', () => {
    const ws = makeStubWorkspace({ packageFeatures: { webgl: ['rune/webgl'] } });
    try {
        execFileSync('bash', [SCRIPT, 'demo', '--split-webgl', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
        });
        assert.equal(existsSync(join(ws.out, 'index.html')), false);
        assert.ok(existsSync(join(ws.out, 'loader.js')));
        assert.ok(existsSync(join(ws.out, 'app-webgl_bg.wasm')));

        const invocations = readFileSync(join(ws.dir, 'cargo-args'), 'utf8')
            .trim()
            .split('---')
            .map((chunk) => chunk.trim().split('\n').filter(Boolean))
            .filter((args) => args.length > 0);
        assert.equal(invocations.length, 2);
        const featIdx = invocations[1].indexOf('--features');
        assert.ok(featIdx >= 0 && invocations[1][featIdx + 1] === 'webgl');

        // Explicit --webgl-feature overrides auto-detection.
        rmSync(join(ws.dir, 'cargo-args'));
        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--webgl-feature', 'custom-gl', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
        });
        const customInvocations = readFileSync(join(ws.dir, 'cargo-args'), 'utf8')
            .trim()
            .split('---')
            .map((chunk) => chunk.trim().split('\n').filter(Boolean))
            .filter((args) => args.length > 0);
        assert.equal(customInvocations.length, 2);
        const customIdx = customInvocations[1].indexOf('--features');
        assert.ok(customIdx >= 0 && customInvocations[1][customIdx + 1] === 'custom-gl');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--features and --no-default-features reach the app\'s cargo build', () => {
    const ws = makeStubWorkspace();
    try {
        execFileSync('bash', [SCRIPT, 'demo', '--no-default-features', '--features', 'web extra', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const args = readFileSync(join(ws.dir, 'cargo-args'), 'utf8').trim().split('\n');
        assert.ok(args.includes('--no-default-features'));
        const at = args.indexOf('--features');
        assert.ok(at >= 0 && args[at + 1] === 'web extra', `one argument, as cargo takes it: ${args.join(' | ')}`);
        // Without them the build passes neither, as before.
        rmSync(join(ws.dir, 'cargo-args'));
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const plain = readFileSync(join(ws.dir, 'cargo-args'), 'utf8');
        assert.ok(!plain.includes('--features') && !plain.includes('--no-default-features'), plain);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('generated index.html in --watch mode starts wasm without navigator.gpu', async () => {
    const ws = makeStubWorkspace();
    let child = null;
    try {
        child = spawn('bash', [SCRIPT, 'demo', '--dev', '--watch', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            detached: true,
            stdio: 'pipe',
        });

        const stampPath = join(ws.out, '.stamp');
        const deadline = Date.now() + 10_000;
        while (!existsSync(stampPath)) {
            if (child.exitCode !== null) {
                throw new Error(`web-build.sh --watch exited early with code ${child.exitCode}`);
            }
            if (Date.now() > deadline) {
                throw new Error('timed out waiting for web-build.sh --watch to finish first build');
            }
            await new Promise((r) => setTimeout(r, 25));
        }

        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(html.includes('<script src="reload.js"></script>'));

        // reload.js must call window.__runeDevSave() right before location.reload(), and still
        // reload when __runeDevSave is absent or throws.
        const reloadJs = readFileSync(join(ws.out, 'reload.js'), 'utf8');
        const runReload = async (makeDevSave) => {
            const events = [];
            let tick = null;
            let cleared = false;
            const stamps = ['100-1', '101-2'];
            const fn = new Function(
                'document',
                'location',
                'window',
                'fetch',
                'setInterval',
                'clearInterval',
                reloadJs,
            );
            const devSave = makeDevSave ? makeDevSave(events) : undefined;
            fn(
                { currentScript: { src: 'http://localhost:8000/reload.js' } },
                { href: 'http://localhost:8000/', reload() { events.push('reload'); } },
                devSave === undefined ? {} : { __runeDevSave: devSave },
                async () => ({ text: async () => stamps.shift() ?? '101-2' }),
                (cb) => { tick = cb; return 42; },
                (id) => { if (id === 42) cleared = true; },
            );
            assert.equal(typeof tick, 'function');
            await tick();
            assert.deepEqual(events, []);
            await tick();
            return { events, cleared };
        };

        const withHook = await runReload((events) => () => { events.push('save'); });
        assert.deepEqual(withHook.events, ['save', 'reload']);
        assert.equal(withHook.cleared, true);

        const noHook = await runReload(null);
        assert.deepEqual(noHook.events, ['reload']);

        const throwingHook = await runReload((events) => () => {
            events.push('save-throw');
            throw new Error('save failed');
        });
        assert.deepEqual(throwingHook.events, ['save-throw', 'reload']);

        const imported = [];
        const initArgs = [];
        const result = await runGeneratedScript(html, {
            navigator: {},
            dynamicImport: async (specifier) => {
                imported.push(specifier);
                return {
                    default: async (arg) => {
                        initArgs.push(arg);
                    },
                };
            },
        });
        assert.equal(imported.length, 1);
        assert.match(imported[0], /^\.\/app\.js\?v=\d+$/);
        assert.equal(initArgs.length, 1);
        assert.match(initArgs[0].module_or_path, /^\.\/app_bg\.wasm\?v=\d+$/);
        assert.equal(result.removed, true);
        assert.deepEqual(result.errors, []);
    } finally {
        if (child && child.pid) {
            try { process.kill(-child.pid, 'SIGTERM'); } catch {}
            await new Promise((r) => {
                if (child.exitCode !== null) return r();
                const timer = setTimeout(r, 1000);
                timer.unref();
                child.once('exit', () => {
                    clearTimeout(timer);
                    r();
                });
            });
        }
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--help works as first argument and documents --size and --size-report', () => {
    const out = execFileSync('bash', [SCRIPT, '--help'], { encoding: 'utf8' });
    assert.match(out, /--size\b/);
    assert.match(out, /--size-report/);
    assert.match(out, /--report\b/);
    assert.match(out, /--report-json/);
});

test('--size sets release size env vars and runs wasm-opt -Oz when available without changing defaults', () => {
    const ws = makeStubWorkspace();
    try {
        const cargoEnvLog = join(ws.dir, 'cargo-env');
        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        writeFileSync(
            cargoPath,
            origCargo.replace(
                'printf \'%s\\n\' "$@" >>',
                `env | grep '^CARGO_PROFILE_RELEASE_' | sort > "${cargoEnvLog}" || true\n    printf '%s\\n' "$@" >>`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        const cleanEnv = { ...ws.env };
        for (const k of Object.keys(cleanEnv)) {
            if (k.startsWith('CARGO_PROFILE_RELEASE_')) delete cleanEnv[k];
        }

        // Default build: OPT_LEVEL=s, LTO=thin, PANIC unset, wasm-opt not run.
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: cleanEnv });
        const defaultEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(defaultEnv, /CARGO_PROFILE_RELEASE_OPT_LEVEL=s/);
        assert.match(defaultEnv, /CARGO_PROFILE_RELEASE_LTO=thin/);
        assert.match(defaultEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1/);
        assert.ok(!defaultEnv.includes('CARGO_PROFILE_RELEASE_PANIC='), defaultEnv);

        // --size without wasm-opt on PATH: sets z/fat/1/abort and succeeds without failing.
        const noOptDir = join(ws.dir, 'no-opt-out');
        const noOptEnv = {
            ...cleanEnv,
            PATH: `${join(ws.dir, 'bin')}:/usr/bin:/bin:${process.env.PATH ?? ''}`,
        };
        execFileSync('bash', [SCRIPT, 'demo', '--size', '--no-html', '--out', noOptDir], { cwd: ws.dir, env: noOptEnv });
        const sizeEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(sizeEnv, /CARGO_PROFILE_RELEASE_OPT_LEVEL=z/);
        assert.match(sizeEnv, /CARGO_PROFILE_RELEASE_LTO=fat/);
        assert.match(sizeEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1/);
        assert.match(sizeEnv, /CARGO_PROFILE_RELEASE_PANIC=abort/);

        // --size with wasm-opt on PATH: invokes wasm-opt -Oz.
        const optLog = join(ws.dir, 'wasm-opt-args');
        const wasmOptPath = join(ws.dir, 'bin', 'wasm-opt');
        writeFileSync(
            wasmOptPath,
            `#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$@" > "${optLog}"
out_file=
in_file=
while (($#)); do
    case "$1" in
        -o) out_file=$2; shift 2 ;;
        -*) shift ;;
        *) in_file=$1; shift ;;
    esac
done
cp "$in_file" "$out_file"
`,
        );
        chmodSync(wasmOptPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--size', '--no-html', '--out', ws.out], { cwd: ws.dir, env: cleanEnv });
        const optArgs = readFileSync(optLog, 'utf8');
        assert.match(optArgs, /^-Oz$/m);

        // Caller overrides for CARGO_PROFILE_RELEASE_* must be honored in both default and --size builds.
        const customEnv = {
            ...cleanEnv,
            CARGO_PROFILE_RELEASE_DEBUG: '2',
            CARGO_PROFILE_RELEASE_STRIP: 'none',
            CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '4',
        };
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: customEnv });
        const defaultOverrideEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(defaultOverrideEnv, /CARGO_PROFILE_RELEASE_DEBUG=2/);
        assert.match(defaultOverrideEnv, /CARGO_PROFILE_RELEASE_STRIP=none/);
        assert.match(defaultOverrideEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4/);

        execFileSync('bash', [SCRIPT, 'demo', '--size', '--no-html', '--out', ws.out], { cwd: ws.dir, env: customEnv });
        const sizeOverrideEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(sizeOverrideEnv, /CARGO_PROFILE_RELEASE_DEBUG=2/);
        assert.match(sizeOverrideEnv, /CARGO_PROFILE_RELEASE_STRIP=none/);
        assert.match(sizeOverrideEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4/);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--size-report / --report / --report-json strips shipped wasm while attributing crates from name section', async () => {
    const { parseWasm } = await import('./wasm-size-report.mjs');
    const ws = makeStubWorkspace();
    try {
        // Construct a synthetic wasm with a code section + custom "name" section and have stub wasm-bindgen emit it.
        const encodeU32 = (n) => {
            const out = [];
            let v = n >>> 0;
            do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
            return out;
        };
        const encodeStr = (s) => { const b = [...new TextEncoder().encode(s)]; return [...encodeU32(b.length), ...b]; };
        const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
        const codePayload = [1, ...encodeU32(48), ...new Array(48).fill(0x01)];
        const fnSub = [1, ...encodeU32(0), ...encodeStr('_ZN4rune4draw17h0123456789abcdefE')];
        const namePayload = [...encodeStr('name'), 1, ...encodeU32(fnSub.length), ...fnSub];
        const synthWasm = new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSec(10, codePayload),
            ...encodeSec(0, namePayload),
        ]);
        const fixturePath = join(ws.dir, 'fixture.wasm');
        writeFileSync(fixturePath, synthWasm);

        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=
out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
cp "${fixturePath}" "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        const textOut = execFileSync(
            'bash',
            [SCRIPT, 'demo', '--report', '--no-html', '--out', ws.out],
            { cwd: ws.dir, env: ws.env, encoding: 'utf8' },
        );
        assert.match(textOut, /=== Wasm Size Report:/);
        assert.match(textOut, /bytes raw \| .* bytes gzip/);
        assert.match(textOut, /Top crates \(by code bytes\):/);
        assert.match(textOut, /\brune\b/);

        // Shipped wasm must have had its name section stripped, and no temp named copy remains.
        const shipped = new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm')));
        assert.equal(parseWasm(shipped).hasNameSection, false);
        assert.equal(existsSync(join(ws.out, '.wasm-size-report.named.wasm')), false);

        // --report-json emits pure parseable JSON on stdout even when preserving a custom index.html.
        const customHtml = '<!doctype html><title>Custom</title>';
        writeFileSync(join(ws.out, 'index.html'), customHtml);
        const jsonOut = execFileSync(
            'bash',
            [SCRIPT, 'demo', '--report-json', '--out', ws.out],
            { cwd: ws.dir, env: ws.env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
        );
        const parsed = JSON.parse(jsonOut);
        assert.equal(parsed.sizes.raw, shipped.length);
        assert.equal(parsed.crates[0].crate, 'rune');
        assert.equal(parsed.has_name_section, true);
        assert.equal(readFileSync(join(ws.out, 'index.html'), 'utf8'), customHtml);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-build patches generated wasm-bindgen glue with releaseInstance() for comma-separated and separate bindings', async () => {
    const scenarios = [
        {
            label: 'comma-separated (wasm-bindgen 0.2.129+)',
            decls: [
                'let wasmModule, wasmInstance, wasm;',
                'let cachedDataViewMemory0 = null, cachedUint8ArrayMemory0 = null;',
            ].join('\n'),
        },
        {
            label: 'separate declarations',
            decls: [
                'let wasm;',
                'let wasmInstance;',
                'let wasmModule;',
                'let cachedDataViewMemory0 = null;',
                'let cachedUint8ArrayMemory0 = null;',
            ].join('\n'),
        },
    ];

    for (const scenario of scenarios) {
        const ws = makeStubWorkspace();
        try {
            const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
            writeFileSync(
                bindgenPath,
                `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=
out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
cat <<'JS' > "$out_dir/\${out_name}.js"
${scenario.decls}
const CLOSURE_DTORS = new FinalizationRegistry(state => state.dtor(state.a, state.b));
const WidgetFinalization = new FinalizationRegistry((ptr) => {
    wasm.__wbg_widget_free(ptr >>> 0, 1);
});
let destroyed = 0;
let freed = 0;
export function __inspectForTest() {
    return { wasm, wasmInstance, wasmModule, cachedDataViewMemory0, cachedUint8ArrayMemory0 };
}
export function __triggerFinalizersForTest() {
    CLOSURE_DTORS._cb({ a: 1, b: 2, dtor: (a, b) => wasm.__wbindgen_destroy_closure(a, b) });
    WidgetFinalization._cb(42);
}
export function __countsForTest() { return { destroyed, freed }; }
export default async function init() {
    wasm = { __wbindgen_destroy_closure() { destroyed += 1; }, __wbg_widget_free() { freed += 1; } };
    wasmInstance = { exports: wasm };
    wasmModule = {};
    cachedDataViewMemory0 = new DataView(new ArrayBuffer(8));
    cachedUint8ArrayMemory0 = new Uint8Array(8);
    return wasm;
}
JS
printf 'export default function init(): Promise<unknown>;\\n' > "$out_dir/\${out_name}.d.ts"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
            );
            chmodSync(bindgenPath, 0o755);

            execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });

            const js = readFileSync(join(ws.out, 'app.js'), 'utf8');
            const dts = readFileSync(join(ws.out, 'app.d.ts'), 'utf8');
            assert.ok(js.includes('export function releaseInstance()'), scenario.label);
            assert.ok(js.includes('wasmModule = undefined;'), scenario.label);
            assert.ok(js.includes('wasmInstance = undefined;'), scenario.label);
            assert.ok(js.includes('wasm = undefined;'), scenario.label);
            assert.ok(js.includes('cachedDataViewMemory0 = null;'), scenario.label);
            assert.ok(js.includes('cachedUint8ArrayMemory0 = null;'), scenario.label);
            assert.ok(dts.includes('export function releaseInstance(): void;'), scenario.label);

            // Execute the patched ES module with a synchronous FakeFinalizationRegistry so we can
            // deterministically invoke its callbacks before and after releaseInstance().
            const origFR = globalThis.FinalizationRegistry;
            globalThis.FinalizationRegistry = class FakeFinalizationRegistry {
                constructor(cb) { this._cb = cb; }
                register() {}
                unregister() {}
            };
            try {
                const mod = await import(`file://${join(ws.out, 'app.js')}?t=${Date.now()}-${Math.random()}`);
                await mod.default();
                mod.__triggerFinalizersForTest();
                assert.deepEqual(mod.__countsForTest(), { destroyed: 1, freed: 1 }, scenario.label);

                mod.releaseInstance();
                assert.deepEqual(mod.__inspectForTest(), {
                    wasm: undefined,
                    wasmInstance: undefined,
                    wasmModule: undefined,
                    cachedDataViewMemory0: null,
                    cachedUint8ArrayMemory0: null,
                }, scenario.label);
                // After releaseInstance(), both FinalizationRegistry callbacks must be silent no-ops.
                assert.doesNotThrow(() => mod.__triggerFinalizersForTest(), scenario.label);
                assert.deepEqual(mod.__countsForTest(), { destroyed: 1, freed: 1 }, scenario.label);
            } finally {
                globalThis.FinalizationRegistry = origFR;
            }
        } finally {
            rmSync(ws.dir, { recursive: true, force: true });
        }
    }
});

test('copy_inter_faces locates full web Inter faces from rune-text dep-info and non-path cargo metadata', () => {
    const faces = ['Inter-Regular.ttf', 'Inter-Medium.ttf', 'Inter-SemiBold.ttf'];
    const toPosix = (p) => p.replace(/\\/g, '/');

    // 1. Path dependency: .d dep-info references .../crates/rune-text/assets/web/first/Inter-Regular.ttf.
    {
        const ws = makeStubWorkspace();
        try {
            const webDir = join(ws.dir, 'crates', 'rune-text', 'assets', 'web');
            mkdirSync(join(webDir, 'first'), { recursive: true });
            for (const f of faces) {
                writeFileSync(join(webDir, f), `dep-info-${f}`);
            }
            writeFileSync(join(webDir, 'first', 'Inter-Regular.ttf'), 'cut-face');

            const cargoPath = join(ws.dir, 'bin', 'cargo');
            const origCargo = readFileSync(cargoPath, 'utf8');
            const cutPath = toPosix(join(webDir, 'first', 'Inter-Regular.ttf'));
            writeFileSync(
                cargoPath,
                origCargo.replace(
                    ': > "$artifact_dir/demo.d"',
                    `printf 'demo.wasm: %s\\n' '${cutPath}' > "$artifact_dir/demo.d"`,
                ),
            );
            chmodSync(cargoPath, 0o755);

            execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });
            for (const f of faces) {
                assert.equal(readFileSync(join(ws.out, f), 'utf8'), `dep-info-${f}`);
            }
        } finally {
            rmSync(ws.dir, { recursive: true, force: true });
        }
    }

    // 2. Non-path dependencies: Cargo.lock + cargo metadata on rune-text / rune-ui-text with embedded-fonts.
    for (const pkgName of ['rune-text', 'rune-ui-text']) {
        const ws = makeStubWorkspace();
        try {
            const vendorPkgDir = join(ws.dir, 'vendor', `${pkgName}-0.1.0`);
            const webDir = join(vendorPkgDir, 'assets', 'web');
            mkdirSync(webDir, { recursive: true });
            for (const f of faces) {
                writeFileSync(join(webDir, f), `meta-${pkgName}-${f}`);
            }

            const source = pkgName === 'rune-ui-text'
                ? 'registry+https://github.com/rust-lang/crates.io-index'
                : 'git+https://github.com/anomalyco/rune#deadbeef';
            writeFileSync(
                join(ws.dir, 'Cargo.lock'),
                `[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n\n[[package]]\nname = "${pkgName}"\nversion = "0.1.0"\nsource = "${source}"\n`,
            );

            const demoId = 'path+file:///demo#0.1.0';
            const textId = `${source}#${pkgName}@0.1.0`;
            const fullMeta = JSON.stringify({
                workspace_root: ws.dir,
                target_directory: join(ws.dir, 'target'),
                workspace_members: [demoId],
                packages: [
                    {
                        id: demoId,
                        name: 'demo',
                        source: null,
                        manifest_path: join(ws.dir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
                    },
                    {
                        id: textId,
                        name: pkgName,
                        source,
                        manifest_path: join(vendorPkgDir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: pkgName.replace(/-/g, '_'), kind: ['lib'], crate_types: ['lib'] }],
                    },
                ],
                resolve: {
                    nodes: [
                        {
                            id: demoId,
                            features: [],
                            deps: [{ pkg: textId, dep_kinds: [{ kind: null }] }],
                        },
                        {
                            id: textId,
                            features: ['embedded-fonts'],
                            deps: [],
                        },
                    ],
                },
            });

            const fullMetaPath = join(ws.dir, 'full-meta.json');
            writeFileSync(fullMetaPath, fullMeta);
            const cargoPath = join(ws.dir, 'bin', 'cargo');
            const origCargo = readFileSync(cargoPath, 'utf8');
            writeFileSync(
                cargoPath,
                origCargo.replace(
                    'if [[ "${1:-}" == "metadata" ]]; then',
                    `if [[ "\${1:-}" == "metadata" && " $* " == *" --filter-platform "* ]]; then\n    cat "${toPosix(fullMetaPath)}"\n    exit 0\nfi\nif [[ "\${1:-}" == "metadata" ]]; then`,
                ),
            );
            chmodSync(cargoPath, 0o755);

            execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });
            for (const f of faces) {
                assert.equal(readFileSync(join(ws.out, f), 'utf8'), `meta-${pkgName}-${f}`, pkgName);
            }
        } finally {
            rmSync(ws.dir, { recursive: true, force: true });
        }
    }

    // 3. When both rune-ui and rune-ui-text have embedded-fonts, prefer rune-ui-text's assets/web,
    //    and fall back to rune's assets/web if rune-text lacks assets/web.
    for (const hasTextWeb of [true, false]) {
        const ws = makeStubWorkspace();
        try {
            const textDir = join(ws.dir, 'vendor', 'rune-ui-text-0.1.0');
            const runeDir = join(ws.dir, 'vendor', 'rune-ui-0.1.0');
            mkdirSync(textDir, { recursive: true });
            mkdirSync(join(runeDir, 'assets', 'web'), { recursive: true });
            for (const f of faces) {
                writeFileSync(join(runeDir, 'assets', 'web', f), `from-rune-ui-${f}`);
            }
            if (hasTextWeb) {
                mkdirSync(join(textDir, 'assets', 'web'), { recursive: true });
                for (const f of faces) {
                    writeFileSync(join(textDir, 'assets', 'web', f), `from-rune-ui-text-${f}`);
                }
            }

            const source = 'registry+https://github.com/rust-lang/crates.io-index';
            writeFileSync(
                join(ws.dir, 'Cargo.lock'),
                `[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n\n[[package]]\nname = "rune-ui"\nversion = "0.1.0"\nsource = "${source}"\n\n[[package]]\nname = "rune-ui-text"\nversion = "0.1.0"\nsource = "${source}"\n`,
            );

            const demoId = 'path+file:///demo#0.1.0';
            const runeId = `${source}#rune-ui@0.1.0`;
            const textId = `${source}#rune-ui-text@0.1.0`;
            const fullMeta = JSON.stringify({
                workspace_root: ws.dir,
                target_directory: join(ws.dir, 'target'),
                workspace_members: [demoId],
                packages: [
                    {
                        id: demoId,
                        name: 'demo',
                        source: null,
                        manifest_path: join(ws.dir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
                    },
                    {
                        id: runeId,
                        name: 'rune-ui',
                        source,
                        manifest_path: join(runeDir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: 'rune', kind: ['lib'], crate_types: ['lib'] }],
                    },
                    {
                        id: textId,
                        name: 'rune-ui-text',
                        source,
                        manifest_path: join(textDir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: 'rune_ui_text', kind: ['lib'], crate_types: ['lib'] }],
                    },
                ],
                resolve: {
                    nodes: [
                        { id: demoId, features: [], deps: [{ pkg: runeId, dep_kinds: [{ kind: null }] }] },
                        { id: runeId, features: ['embedded-fonts'], deps: [{ pkg: textId, dep_kinds: [{ kind: null }] }] },
                        { id: textId, features: ['embedded-fonts'], deps: [] },
                    ],
                },
            });

            const fullMetaPath = join(ws.dir, 'full-meta.json');
            writeFileSync(fullMetaPath, fullMeta);
            const metaArgsLog = join(ws.dir, 'meta-args');
            const cargoPath = join(ws.dir, 'bin', 'cargo');
            const origCargo = readFileSync(cargoPath, 'utf8');
            writeFileSync(
                cargoPath,
                origCargo.replace(
                    'if [[ "${1:-}" == "metadata" ]]; then',
                    `if [[ "\${1:-}" == "metadata" && " $* " == *" --filter-platform "* ]]; then\n    printf '%s\\n' "$@" > "${toPosix(metaArgsLog)}"\n    cat "${toPosix(fullMetaPath)}"\n    exit 0\nfi\nif [[ "\${1:-}" == "metadata" ]]; then`,
                ),
            );
            chmodSync(cargoPath, 0o755);

            const extraArgs = hasTextWeb
                ? ['--no-default-features', '--features', 'embedded-fonts']
                : [];
            execFileSync('bash', [SCRIPT, 'demo', ...extraArgs, '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });
            const prefix = hasTextWeb ? 'from-rune-ui-text' : 'from-rune-ui';
            for (const f of faces) {
                assert.equal(readFileSync(join(ws.out, f), 'utf8'), `${prefix}-${f}`);
            }
            if (hasTextWeb) {
                const logged = readFileSync(metaArgsLog, 'utf8').trim().split('\n');
                assert.ok(logged.includes('--manifest-path'), `expected --manifest-path in ${logged.join(' ')}`);
                assert.ok(logged.includes('--no-default-features'), `expected --no-default-features in ${logged.join(' ')}`);
                const featIdx = logged.indexOf('--features');
                assert.ok(featIdx >= 0 && logged[featIdx + 1] === 'embedded-fonts', `expected --features embedded-fonts in ${logged.join(' ')}`);
            }
        } finally {
            rmSync(ws.dir, { recursive: true, force: true });
        }
    }
});
