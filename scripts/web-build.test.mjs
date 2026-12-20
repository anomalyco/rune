import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join, resolve } from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SCRIPT = resolve(fileURLToPath(new URL('./web-build.sh', import.meta.url)));
const toPosix = (p) => p.replace(/\\/g, '/');
const sha256_16 = (filePath) => createHash('sha256').update(readFileSync(filePath)).digest('hex').slice(0, 16);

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
    printf '%s\\n' "$@" >> "${toPosix(join(dir, 'cargo-args'))}"
    printf -- '---\\n' >> "${toPosix(join(dir, 'cargo-args'))}"
    profile=release
    for ((i = 1; i <= $#; i++)); do
        if [[ "\${!i}" == "--profile" ]]; then
            next=$((i + 1))
            profile="\${!next}"
        fi
    done
    artifact_dir="${toPosix(target)}/wasm32-unknown-unknown/\${profile}"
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
    printf '\\0asm\\1\\0\\0\\0\\0\\022\\005webgl-extra-bytes' > "$out_dir/\${out_name}_bg.wasm"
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
            PATH: `${bin}${delimiter}${process.env.PATH ?? ''}`,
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
        .replace(/^\s*import\s+init\s+from\s+['"]\.\/app\.js(?:\?v=[0-9a-f]{16})?['"];\s*/m, '')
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

        const appJsHash = sha256_16(join(ws.out, 'app.js'));
        const appWasmHash = sha256_16(join(ws.out, 'app_bg.wasm'));
        assert.ok(html.includes(`import init from './app.js?v=${appJsHash}';`), html);
        assert.ok(html.includes(`await init({ module_or_path: './app_bg.wasm?v=${appWasmHash}' });`), html);

        // Missing navigator.gpu (Firefox without WebGPU, Chrome on blocklisted GPU, insecure origin):
        // must still call init() instead of throwing before wasm starts.
        let calls = 0;
        const initArgs = [];
        const noGpu = await runGeneratedScript(html, {
            navigator: {},
            init: async (arg) => { calls += 1; initArgs.push(arg); },
        });
        assert.equal(calls, 1, 'init() must run when navigator.gpu is absent');
        assert.deepEqual(initArgs, [{ module_or_path: `./app_bg.wasm?v=${appWasmHash}` }]);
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

        const expectedVersions = {
            webgpu: {
                js: sha256_16(join(ws.out, 'app.js')),
                wasm: sha256_16(join(ws.out, 'app_bg.wasm')),
            },
            webgl: {
                js: sha256_16(join(ws.out, 'app-webgl.js')),
                wasm: sha256_16(join(ws.out, 'app-webgl_bg.wasm')),
            },
        };
        const loaderJs = readFileSync(join(ws.out, 'loader.js'), 'utf8');
        assert.ok(!loaderJs.includes('const BUILD_VERSIONS = null;'), 'loader.js must stamp BUILD_VERSIONS');
        assert.ok(
            loaderJs.includes(`const BUILD_VERSIONS = ${JSON.stringify(expectedVersions)};`),
            'loader.js must embed exact 16-hex SHA-256 hashes for both variants',
        );

        const loaderHash = sha256_16(join(ws.out, 'loader.js'));
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(html.includes(`import { bootRune } from './loader.js?v=${loaderHash}';`), html);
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
            if (process.platform === 'win32') {
                try { execFileSync('taskkill', ['/T', '/F', '/PID', String(child.pid)], { stdio: 'ignore' }); } catch {}
            } else {
                try { process.kill(-child.pid, 'SIGTERM'); } catch {}
            }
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
        rmSync(ws.dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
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
                `env | grep '^CARGO_PROFILE_RELEASE_' | sort > "${toPosix(cargoEnvLog)}" || true\n    printf '%s\\n' "$@" >>`,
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
            PATH: [join(ws.dir, 'bin'), '/usr/bin', '/bin', process.env.PATH ?? ''].filter(Boolean).join(delimiter),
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
printf '%s\\n' "$@" > "${toPosix(optLog)}"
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
cp "${toPosix(fixturePath)}" "$out_dir/\${out_name}_bg.wasm"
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
                const mod = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=${Date.now()}-${Math.random()}`);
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

    // 1. Path dependency: .d dep-info references .../crates/rune-text-fonts/assets/web/first/Inter-Regular.ttf.
    {
        const ws = makeStubWorkspace();
        try {
            const webDir = join(ws.dir, 'crates', 'rune-text-fonts', 'assets', 'web');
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
    for (const pkgName of ['rune-text-fonts', 'rune-ui-text-fonts', 'rune-text', 'rune-ui-text']) {
        const ws = makeStubWorkspace();
        try {
            const vendorPkgDir = join(ws.dir, 'vendor', `${pkgName}-0.1.0`);
            const webDir = join(vendorPkgDir, 'assets', 'web');
            mkdirSync(webDir, { recursive: true });
            for (const f of faces) {
                writeFileSync(join(webDir, f), `meta-${pkgName}-${f}`);
            }

            const source = pkgName.startsWith('rune-ui-')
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

test('content-addresses snippets across V1->V2 edits with the same crate disambiguator and stays deterministic (#7185)', async () => {
    const ws = makeStubWorkspace();
    try {
        const snippetBodyPath = join(ws.dir, 'snippet-body.js');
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
mkdir -p "$out_dir/snippets/rune-0123456789abcdef"
cp "${toPosix(snippetBodyPath)}" "$out_dir/snippets/rune-0123456789abcdef/inline0.js"
cat <<'JS' > "$out_dir/\${out_name}.js"
import { version } from './snippets/rune-0123456789abcdef/inline0.js';
export function snippetVersion() { return version; }
export function defaultWasmUrl() { return new URL('app_bg.wasm', import.meta.url).href; }
export default async function init() {}
JS
printf "import './snippets/rune-0123456789abcdef/inline0.js';\\nexport default function init(): Promise<unknown>;\\n" > "$out_dir/\${out_name}.d.ts"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        // V1 build
        writeFileSync(snippetBodyPath, "export const version = 'v1';\n");
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const dirsV1 = readdirSync(join(ws.out, 'snippets')).sort();
        assert.equal(dirsV1.length, 1);
        assert.match(dirsV1[0], /^rune-[0-9a-f]{16}$/);
        assert.notEqual(dirsV1[0], 'rune-0123456789abcdef');

        const jsV1 = readFileSync(join(ws.out, 'app.js'), 'utf8');
        const dtsV1 = readFileSync(join(ws.out, 'app.d.ts'), 'utf8');
        assert.ok(jsV1.includes(`'./snippets/${dirsV1[0]}/inline0.js'`), jsV1);
        assert.ok(!jsV1.includes('rune-0123456789abcdef'), jsV1);
        assert.ok(!jsV1.includes('?v='), 'app.js must keep Vite-clean paths free of ?v=');
        assert.ok(jsV1.includes("new URL('app_bg.wasm', import.meta.url)"), jsV1);
        assert.ok(dtsV1.includes(`'./snippets/${dirsV1[0]}/inline0.js'`), dtsV1);

        const modV1 = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=v1-${Date.now()}`);
        assert.equal(modV1.snippetVersion(), 'v1');

        const jsHashV1 = sha256_16(join(ws.out, 'app.js'));
        const wasmHashV1 = sha256_16(join(ws.out, 'app_bg.wasm'));
        const htmlV1 = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(htmlV1.includes(`import init from './app.js?v=${jsHashV1}';`), htmlV1);
        assert.ok(htmlV1.includes(`await init({ module_or_path: './app_bg.wasm?v=${wasmHashV1}' });`), htmlV1);

        // Identical rebuild must produce byte-identical folder name, app.js hash, and index.html.
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.deepEqual(readdirSync(join(ws.out, 'snippets')).sort(), dirsV1);
        assert.equal(sha256_16(join(ws.out, 'app.js')), jsHashV1);
        assert.equal(readFileSync(join(ws.out, 'index.html'), 'utf8'), htmlV1);

        // V2 build: same crate disambiguator, changed snippet content.
        writeFileSync(snippetBodyPath, "export const version = 'v2';\n");
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const dirsV2 = readdirSync(join(ws.out, 'snippets')).sort();
        assert.equal(dirsV2.length, 1, 'old V1 snippet folder must be purged on rebuild');
        assert.match(dirsV2[0], /^rune-[0-9a-f]{16}$/);
        assert.notEqual(dirsV2[0], dirsV1[0]);
        assert.equal(existsSync(join(ws.out, 'snippets', dirsV1[0])), false);

        const jsV2 = readFileSync(join(ws.out, 'app.js'), 'utf8');
        assert.ok(jsV2.includes(`'./snippets/${dirsV2[0]}/inline0.js'`), jsV2);
        assert.ok(!jsV2.includes(dirsV1[0]), jsV2);

        const jsHashV2 = sha256_16(join(ws.out, 'app.js'));
        assert.notEqual(jsHashV2, jsHashV1);
        const htmlV2 = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(htmlV2.includes(`import init from './app.js?v=${jsHashV2}';`), htmlV2);

        const modV2 = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=v2-${Date.now()}`);
        assert.equal(modV2.snippetVersion(), 'v2');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--dual-gpu deduplicates identical snippets across variant crate disambiguators and stamps loader.js', async () => {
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
if [[ "$out_name" == "app-webgl" ]]; then
    mkdir -p "$out_dir/snippets/rune-2222222222222222" "$out_dir/snippets/webgl-only-bbbb111122223333"
    printf "export const shared = 'same-snippet';\\n" > "$out_dir/snippets/rune-2222222222222222/inline0.js"
    printf "export const variant = 'webgl';\\n" > "$out_dir/snippets/webgl-only-bbbb111122223333/gl.js"
    cat <<'JS' > "$out_dir/\${out_name}.js"
import { shared } from './snippets/rune-2222222222222222/inline0.js';
import { variant } from "./snippets/webgl-only-bbbb111122223333/gl.js";
export function info() { return { shared, variant }; }
export default async function init() {}
JS
    printf '\\0asm\\1\\0\\0\\0\\0\\022\\005webgl-extra-bytes' > "$out_dir/\${out_name}_bg.wasm"
else
    mkdir -p "$out_dir/snippets/rune-1111111111111111" "$out_dir/snippets/webgpu-only-aaaa111122223333"
    printf "export const shared = 'same-snippet';\\n" > "$out_dir/snippets/rune-1111111111111111/inline0.js"
    printf "export const variant = 'webgpu';\\n" > "$out_dir/snippets/webgpu-only-aaaa111122223333/gpu.js"
    cat <<'JS' > "$out_dir/\${out_name}.js"
import { shared } from './snippets/rune-1111111111111111/inline0.js';
import { variant } from "./snippets/webgpu-only-aaaa111122223333/gpu.js";
export function info() { return { shared, variant }; }
export default async function init() {}
JS
    printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
fi
`,
        );
        chmodSync(bindgenPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const dirs = readdirSync(join(ws.out, 'snippets')).sort();
        const runeDirs = dirs.filter((d) => d.startsWith('rune-'));
        assert.equal(runeDirs.length, 1, `identical rune snippets must deduplicate into one folder: ${dirs.join(', ')}`);
        assert.match(runeDirs[0], /^rune-[0-9a-f]{16}$/);
        assert.notEqual(runeDirs[0], 'rune-1111111111111111');
        assert.notEqual(runeDirs[0], 'rune-2222222222222222');
        assert.equal(dirs.length, 3, `expected shared rune + webgpu-only + webgl-only: ${dirs.join(', ')}`);

        const webgpuJs = readFileSync(join(ws.out, 'app.js'), 'utf8');
        const webglJs = readFileSync(join(ws.out, 'app-webgl.js'), 'utf8');
        assert.ok(webgpuJs.includes(`'./snippets/${runeDirs[0]}/inline0.js'`), webgpuJs);
        assert.ok(webglJs.includes(`'./snippets/${runeDirs[0]}/inline0.js'`), webglJs);

        const gpuMod = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=gpu-${Date.now()}`);
        const glMod = await import(`${pathToFileURL(join(ws.out, 'app-webgl.js')).href}?t=gl-${Date.now()}`);
        assert.deepEqual(gpuMod.info(), { shared: 'same-snippet', variant: 'webgpu' });
        assert.deepEqual(glMod.info(), { shared: 'same-snippet', variant: 'webgl' });

        // Built loader.js uses its stamped BUILD_VERSIONS automatically.
        const builtLoader = await import(`${pathToFileURL(join(ws.out, 'loader.js')).href}?t=loader-${Date.now()}`);
        assert.deepEqual(builtLoader.variantPaths('webgpu'), {
            variant: 'webgpu',
            js: `./app.js?v=${sha256_16(join(ws.out, 'app.js'))}`,
            wasm: `./app_bg.wasm?v=${sha256_16(join(ws.out, 'app_bg.wasm'))}`,
        });
        assert.deepEqual(builtLoader.variantPaths('webgl'), {
            variant: 'webgl',
            js: `./app-webgl.js?v=${sha256_16(join(ws.out, 'app-webgl.js'))}`,
            wasm: `./app-webgl_bg.wasm?v=${sha256_16(join(ws.out, 'app-webgl_bg.wasm'))}`,
        });
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('manifest-tracked pruning preserves pre-existing user files and removes stale Rune outputs across flag transitions', () => {
    const ws = makeStubWorkspace();
    try {
        const emitExtraFlag = join(ws.dir, 'emit-extra');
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
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
if [[ -f "${toPosix(emitExtraFlag)}" ]]; then
    mkdir -p "$out_dir/snippets/rune-0123456789abcdef"
    printf 'export const x = 1;\\n' > "$out_dir/snippets/rune-0123456789abcdef/inline0.js"
    printf 'export default function init(): Promise<unknown>;\\n' > "$out_dir/\${out_name}.d.ts"
    printf 'export const memory: WebAssembly.Memory;\\n' > "$out_dir/\${out_name}_bg.wasm.d.ts"
fi
`,
        );
        chmodSync(bindgenPath, 0o755);

        // Pre-populate $out before the first build with user-owned files whose names overlap
        // optional managed artifacts (`loader.js`, `math/custom.txt`) plus custom static files.
        mkdirSync(join(ws.out, 'math'), { recursive: true });
        const customLoader = 'export async function bootRune() { return "custom"; }\n';
        writeFileSync(join(ws.out, 'loader.js'), customLoader);
        writeFileSync(join(ws.out, 'math', 'custom.txt'), 'user-owned math\n');
        const customHtml = '<!doctype html><title>Custom Unmarked</title>';
        writeFileSync(join(ws.out, 'index.html'), customHtml);
        writeFileSync(join(ws.out, 'favicon.ico'), 'ico-bytes');
        writeFileSync(join(ws.out, '_headers'), '/*\n  Cache-Control: public\n');

        // Build 1 (single-GPU): must NOT delete pre-existing user loader.js or math/custom.txt.
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(readFileSync(join(ws.out, 'loader.js'), 'utf8'), customLoader);
        assert.equal(readFileSync(join(ws.out, 'math', 'custom.txt'), 'utf8'), 'user-owned math\n');
        assert.equal(readFileSync(join(ws.out, 'index.html'), 'utf8'), customHtml);
        assert.equal(readFileSync(join(ws.out, 'favicon.ico'), 'utf8'), 'ico-bytes');
        assert.equal(readFileSync(join(ws.out, '_headers'), 'utf8'), '/*\n  Cache-Control: public\n');
        const manifest1 = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifest1, ['app.js', 'app_bg.wasm', 'assets.json']);

        // --dual-gpu into a directory containing an untracked custom user loader.js must fail closed
        // and leave the custom loader.js and existing $out completely untouched.
        writeFileSync(emitExtraFlag, '1');
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            }),
            /refusing to overwrite existing custom .*loader\.js/,
        );
        assert.equal(readFileSync(join(ws.out, 'loader.js'), 'utf8'), customLoader);
        assert.equal(existsSync(join(ws.out, 'app-webgl.js')), false);
        assert.equal(existsSync(join(ws.out, 'snippets')), false);

        // Separate clean --out directory for --dual-gpu -> single-GPU transition pruning
        // (seeded with a legacy pre-manifest Rune loader.js to confirm seamless upgrade too).
        const dualOut = join(ws.dir, 'dual-out');
        mkdirSync(join(dualOut, 'math'), { recursive: true });
        writeFileSync(
            join(dualOut, 'loader.js'),
            '// Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`.\nexport async function bootRune(options = {}) {}\n',
        );
        writeFileSync(join(dualOut, 'math', 'custom.txt'), 'user-owned math\n');
        writeFileSync(join(dualOut, 'index.html'), customHtml);
        writeFileSync(join(dualOut, 'favicon.ico'), 'ico-bytes');
        writeFileSync(join(dualOut, '_headers'), '/*\n  Cache-Control: public\n');

        // Build 2 (--dual-gpu with snippets and .d.ts): upgrades Rune loader.js and records all dual-GPU files in manifest.
        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', dualOut], { cwd: ws.dir, env: ws.env });
        assert.ok(existsSync(join(dualOut, 'app-webgl.js')));
        assert.ok(existsSync(join(dualOut, 'app-webgl.d.ts')));
        assert.ok(existsSync(join(dualOut, 'app-webgl_bg.wasm')));
        assert.ok(existsSync(join(dualOut, 'app-webgl_bg.wasm.d.ts')));
        assert.ok(existsSync(join(dualOut, 'loader.js')));
        assert.ok(readFileSync(join(dualOut, 'loader.js'), 'utf8').includes('const BUILD_VERSIONS = {'));
        assert.ok(existsSync(join(dualOut, 'snippets')));
        assert.equal(readFileSync(join(dualOut, 'math', 'custom.txt'), 'utf8'), 'user-owned math\n');

        const manifest2 = readFileSync(join(dualOut, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.ok(
            manifest2.some((line) => /^snippets\/rune-[0-9a-f]{16}\/inline0\.js$/.test(line)),
            `manifest must track exact snippet file paths, got: ${manifest2.join(', ')}`,
        );
        assert.ok(!manifest2.includes('snippets'), 'manifest must record file paths, not directory names');

        // Defense in depth: even if non-allowlisted or traversal entries appeared in the manifest, never prune them.
        writeFileSync(
            join(dualOut, '.rune-web-build-manifest'),
            `${readFileSync(join(dualOut, '.rune-web-build-manifest'), 'utf8')}index.html\nfavicon.ico\n../outside\n/abs.js\nmath/../favicon.ico\n`,
        );

        // Build 3 (single-GPU without snippets or .d.ts): prunes manifest-tracked Rune files and now-empty snippet dirs only.
        rmSync(emitExtraFlag);
        execFileSync('bash', [SCRIPT, 'demo', '--out', dualOut], { cwd: ws.dir, env: ws.env });

        for (const pruned of [
            'app.d.ts',
            'app_bg.wasm.d.ts',
            'app-webgl.js',
            'app-webgl.d.ts',
            'app-webgl_bg.wasm',
            'app-webgl_bg.wasm.d.ts',
            'loader.js',
            'snippets',
        ]) {
            assert.equal(existsSync(join(dualOut, pruned)), false, `expected stale managed artifact ${pruned} to be pruned`);
        }

        // Current build outputs, untracked user math/, and custom user files remain untouched.
        assert.ok(existsSync(join(dualOut, 'app.js')));
        assert.ok(existsSync(join(dualOut, 'app_bg.wasm')));
        assert.equal(readFileSync(join(dualOut, 'math', 'custom.txt'), 'utf8'), 'user-owned math\n');
        assert.equal(readFileSync(join(dualOut, 'index.html'), 'utf8'), customHtml);
        assert.equal(readFileSync(join(dualOut, 'favicon.ico'), 'utf8'), 'ico-bytes');
        assert.equal(readFileSync(join(dualOut, '_headers'), 'utf8'), '/*\n  Cache-Control: public\n');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('non-destructive publication preserves user math/custom.txt when math is enabled and prunes only Rune math files when disabled', () => {
    const ws = makeStubWorkspace();
    try {
        const mathSrcDir = join(ws.dir, 'crates', 'rune-kit-core', 'assets', 'math');
        mkdirSync(mathSrcDir, { recursive: true });
        writeFileSync(join(mathSrcDir, 'ratex-math.wasm.deflate'), 'rune-ratex-bytes');
        writeFileSync(join(mathSrcDir, 'katex-fonts.pack.deflate'), 'rune-katex-bytes');

        const mathEnabledFlag = join(ws.dir, 'math-enabled');
        writeFileSync(mathEnabledFlag, '1');
        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const ratexDep = toPosix(join(mathSrcDir, 'ratex-math.wasm.deflate'));
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `if [[ -f "${toPosix(mathEnabledFlag)}" ]]; then printf 'demo.wasm: %s\\n' '${ratexDep}' > "$artifact_dir/demo.d"; else : > "$artifact_dir/demo.d"; fi`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        // Pre-existing user file inside math/ before math-enabled build.
        mkdirSync(join(ws.out, 'math'), { recursive: true });
        writeFileSync(join(ws.out, 'math', 'custom.txt'), 'keep-me-even-with-math\n');

        // Build 1: math enabled -> installs content-hashed Rune math assets beside math/custom.txt without deleting it.
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(readFileSync(join(ws.out, 'math', 'custom.txt'), 'utf8'), 'keep-me-even-with-math\n');
        const ratexHash12 = createHash('sha256').update('rune-ratex-bytes').digest('hex').slice(0, 12);
        const katexHash12 = createHash('sha256').update('rune-katex-bytes').digest('hex').slice(0, 12);
        const hashedRatex = `ratex-math.${ratexHash12}.wasm.deflate`;
        const hashedKatex = `katex-fonts.${katexHash12}.pack.deflate`;
        assert.equal(readFileSync(join(ws.out, 'math', hashedRatex), 'utf8'), 'rune-ratex-bytes');
        assert.equal(readFileSync(join(ws.out, 'math', hashedKatex), 'utf8'), 'rune-katex-bytes');
        assert.equal(existsSync(join(ws.out, 'math', 'ratex-math.wasm.deflate')), false);
        assert.equal(existsSync(join(ws.out, 'math', 'katex-fonts.pack.deflate')), false);
        const manifestWithMath = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifestWithMath, [
            'app.js',
            'app_bg.wasm',
            'assets.json',
            `math/${hashedKatex}`,
            `math/${hashedRatex}`,
        ]);

        // Build 2: math disabled -> prunes only Rune's math files while keeping math/ and math/custom.txt.
        rmSync(mathEnabledFlag);
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(existsSync(join(ws.out, 'math', hashedRatex)), false);
        assert.equal(existsSync(join(ws.out, 'math', hashedKatex)), false);
        assert.equal(readFileSync(join(ws.out, 'math', 'custom.txt'), 'utf8'), 'keep-me-even-with-math\n');
        const manifestWithoutMath = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifestWithoutMath, ['app.js', 'app_bg.wasm', 'assets.json']);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('rejects symlinks inside wasm-bindgen snippets and leaves $out unmutated', () => {
    const ws = makeStubWorkspace();
    try {
        mkdirSync(ws.out, { recursive: true });
        writeFileSync(join(ws.out, 'app.js'), '// previous build\n');
        const secretPath = join(ws.dir, 'outside-secret.js');
        writeFileSync(secretPath, 'export const secret = 1;\n');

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
mkdir -p "$out_dir/snippets/rune-0123456789abcdef"
python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "${toPosix(secretPath)}" "$out_dir/snippets/rune-0123456789abcdef/linked.js"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            }),
            /refusing symlink in wasm-bindgen snippets/,
        );

        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), '// previous build\n');
        assert.equal(existsSync(join(ws.out, 'snippets')), false);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('content-addresses unsuffixed and multi-file snippet trees using sorted POSIX path SHA-256', async () => {
    const ws = makeStubWorkspace();
    try {
        const uniqueFiles = new Map([
            ['inline0.js', "export const unique = 'u1';\n"],
        ]);
        const multiFiles = new Map([
            ['b/two.js', 'export const two = 2;\n'],
            ['a.js', 'export const a = 1;\n'],
            ['b/one.js', 'export const one = 1;\n'],
        ]);

        const computeTreeHash16 = (fileMap) => {
            const h = createHash('sha256');
            for (const rel of [...fileMap.keys()].sort()) {
                const data = Buffer.from(fileMap.get(rel), 'utf8');
                h.update(Buffer.from(`${rel.length}:${rel}\0`, 'utf8'));
                const lenBuf = Buffer.alloc(8);
                lenBuf.writeBigUInt64LE(BigInt(data.length));
                h.update(lenBuf);
                h.update(data);
            }
            return h.digest('hex').slice(0, 16);
        };

        const expectedUnique = `unique-${computeTreeHash16(uniqueFiles)}`;
        const expectedMulti = `multi-${computeTreeHash16(multiFiles)}`;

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
mkdir -p "$out_dir/snippets/unique" "$out_dir/snippets/multi-0123456789abcdef/b"
printf "export const unique = 'u1';\\n" > "$out_dir/snippets/unique/inline0.js"
printf 'export const two = 2;\\n' > "$out_dir/snippets/multi-0123456789abcdef/b/two.js"
printf 'export const a = 1;\\n' > "$out_dir/snippets/multi-0123456789abcdef/a.js"
printf 'export const one = 1;\\n' > "$out_dir/snippets/multi-0123456789abcdef/b/one.js"
cat <<'JS' > "$out_dir/\${out_name}.js"
import { unique } from './snippets/unique/inline0.js';
import { a } from './snippets/multi-0123456789abcdef/a.js';
import { one } from "./snippets/multi-0123456789abcdef/b/one.js";
import { two } from './snippets/multi-0123456789abcdef/b/two.js';
export function summary() { return { unique, a, one, two }; }
export default async function init() {}
JS
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const dirs = readdirSync(join(ws.out, 'snippets')).sort();
        assert.deepEqual(dirs, [expectedMulti, expectedUnique].sort());

        const js = readFileSync(join(ws.out, 'app.js'), 'utf8');
        assert.ok(js.includes(`'./snippets/${expectedUnique}/inline0.js'`), js);
        assert.ok(js.includes(`'./snippets/${expectedMulti}/a.js'`), js);
        assert.ok(js.includes(`"./snippets/${expectedMulti}/b/one.js"`), js);
        assert.ok(js.includes(`'./snippets/${expectedMulti}/b/two.js'`), js);

        const mod = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=multi-${Date.now()}`);
        assert.deepEqual(mod.summary(), { unique: 'u1', a: 1, one: 1, two: 2 });
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('content-addressing rewrites real _bg.wasm section 2 imports before wasm-opt and executes via V8 WebAssembly.instantiate (#7229)', async () => {
    const ws = makeStubWorkspace();
    try {
        const encU32 = (n) => {
            const out = [];
            let v = n >>> 0;
            do {
                let b = v & 0x7f;
                v >>>= 7;
                if (v !== 0) b |= 0x80;
                out.push(b);
            } while (v !== 0);
            return Buffer.from(out);
        };
        const encStr = (s) => {
            const raw = Buffer.from(s, 'utf8');
            return Buffer.concat([encU32(raw.length), raw]);
        };
        const encSec = (id, payload) => Buffer.concat([Buffer.from([id]), encU32(payload.length), payload]);

        const oldBridgeMod = './snippets/rune-bcdf3621eaa7cec8/src/platform/web/bridge.js';
        const oldInlineMod = './snippets/unique/inline0.js';
        const dataSentinel = `${oldBridgeMod}|${oldInlineMod}`;
        const dataSentinelBytes = Buffer.from(dataSentinel, 'utf8');

        // Real executable Wasm module:
        // - type 0: () -> i32
        // - import 0 (func 0): bridgePing() -> i32 from oldBridgeMod
        // - import 1 (func 1): inlinePing() -> i32 from oldInlineMod
        // - func 2 (call_both): call 0; call 1; i32.add -> returns 40 + 2 = 42
        // - memory 0 (min 1 page) exported as "memory"
        // - active Data Section (id 11) at offset 0 holding the exact old snippet paths!
        const typeSec = encSec(1, Buffer.concat([encU32(1), Buffer.from([0x60, 0x00, 0x01, 0x7f])]));
        const importSec = encSec(
            2,
            Buffer.concat([
                encU32(2),
                encStr(oldBridgeMod), encStr('bridgePing'), Buffer.from([0x00, 0x00]),
                encStr(oldInlineMod), encStr('inlinePing'), Buffer.from([0x00, 0x00]),
            ]),
        );
        const funcSec = encSec(3, Buffer.concat([encU32(1), encU32(0)]));
        const memSec = encSec(5, Buffer.concat([encU32(1), Buffer.from([0x00, 0x01])]));
        const exportSec = encSec(
            7,
            Buffer.concat([
                encU32(2),
                encStr('memory'), Buffer.from([0x02, 0x00]),
                encStr('call_both'), Buffer.from([0x00, 0x02]),
            ]),
        );
        const body = Buffer.from([0x00, 0x10, 0x00, 0x10, 0x01, 0x6a, 0x0b]);
        const codeSec = encSec(10, Buffer.concat([encU32(1), encU32(body.length), body]));
        const dataSeg = Buffer.concat([
            Buffer.from([0x00, 0x41, 0x00, 0x0b]),
            encU32(dataSentinelBytes.length),
            dataSentinelBytes,
        ]);
        const dataSec = encSec(11, Buffer.concat([encU32(1), dataSeg]));

        const unpatchedWasm = Buffer.concat([
            Buffer.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]),
            typeSec,
            importSec,
            funcSec,
            memSec,
            exportSec,
            codeSec,
            dataSec,
        ]);
        const unpatchedWasmPath = join(ws.dir, 'unpatched_bg.wasm');
        writeFileSync(unpatchedWasmPath, unpatchedWasm);
        const unpatchedHash = sha256_16(unpatchedWasmPath);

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
mkdir -p "$out_dir/snippets/rune-bcdf3621eaa7cec8/src/platform/web" "$out_dir/snippets/unique"
printf 'export function bridgePing() { return 40; }\\n' > "$out_dir/snippets/rune-bcdf3621eaa7cec8/src/platform/web/bridge.js"
printf 'export function inlinePing() { return 2; }\\n' > "$out_dir/snippets/unique/inline0.js"
cat <<'JS' > "$out_dir/\${out_name}.js"
import { readFileSync } from 'node:fs';
import * as import0 from './snippets/rune-bcdf3621eaa7cec8/src/platform/web/bridge.js';
import * as import1 from './snippets/unique/inline0.js';

let wasm;
function __wbg_get_imports() {
    const imports = { __proto__: null };
    imports['./snippets/rune-bcdf3621eaa7cec8/src/platform/web/bridge.js'] = import0;
    imports['./snippets/unique/inline0.js'] = import1;
    return imports;
}
export function call_both() { return wasm.call_both(); }
export function getMemory() { return wasm.memory; }
export default async function init() {
    const wasmBytes = readFileSync(new URL('app_bg.wasm', import.meta.url));
    const { instance } = await WebAssembly.instantiate(wasmBytes, __wbg_get_imports());
    wasm = instance.exports;
    return wasm;
}
JS
cp "${toPosix(unpatchedWasmPath)}" "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        // Stub wasm-opt asserts via V8 WebAssembly.Module.imports() that the wasm imports
        // are ALREADY content-addressed BEFORE wasm-opt runs.
        const optImportsLog = join(ws.dir, 'wasm-opt-imports.json');
        const wasmOptPath = join(ws.dir, 'bin', 'wasm-opt');
        writeFileSync(
            wasmOptPath,
            `#!/usr/bin/env bash
set -euo pipefail
in_file=
out_file=
while (($#)); do
    case "$1" in
        -o) out_file=$2; shift 2 ;;
        -*) shift ;;
        *) in_file=$1; shift ;;
    esac
done
"${toPosix(process.execPath)}" -e '
const fs = require("node:fs");
const bytes = fs.readFileSync(process.argv[1]);
const imports = WebAssembly.Module.imports(new WebAssembly.Module(bytes));
fs.writeFileSync(process.argv[2], JSON.stringify(imports));
' "$in_file" "${toPosix(optImportsLog)}"
cp "$in_file" "$out_file"
`,
        );
        chmodSync(wasmOptPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--opt', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const snippetDirs = readdirSync(join(ws.out, 'snippets')).sort();
        const runeDir = snippetDirs.find((d) => d.startsWith('rune-'));
        const uniqueDir = snippetDirs.find((d) => d.startsWith('unique-'));
        assert.ok(runeDir && runeDir !== 'rune-bcdf3621eaa7cec8', snippetDirs.join(', '));
        assert.ok(uniqueDir && /^unique-[0-9a-f]{16}$/.test(uniqueDir), snippetDirs.join(', '));

        // 1. wasm-opt received already-patched section 2 imports BEFORE optimizing.
        const optImports = JSON.parse(readFileSync(optImportsLog, 'utf8'));
        assert.deepEqual(
            optImports.map((entry) => [entry.module, entry.name]),
            [
                [`./snippets/${runeDir}/src/platform/web/bridge.js`, 'bridgePing'],
                [`./snippets/${uniqueDir}/inline0.js`, 'inlinePing'],
            ],
        );

        // 2. Real V8 WebAssembly.instantiate() via generated app.js executes both snippet imports!
        const mod = await import(`${pathToFileURL(join(ws.out, 'app.js')).href}?t=wasm-inst-${Date.now()}`);
        await mod.default();
        assert.equal(mod.call_both(), 42);

        // 3. Data Section (id 11) bytes at linear memory offset 0 stayed byte-for-byte untouched!
        const memSlice = Buffer.from(new Uint8Array(mod.getMemory().buffer, 0, dataSentinelBytes.length)).toString('utf8');
        assert.equal(memSlice, dataSentinel);

        // 4. index.html ?v= hashes the patched app_bg.wasm (not unpatched).
        const patchedHash = sha256_16(join(ws.out, 'app_bg.wasm'));
        assert.notEqual(patchedHash, unpatchedHash);
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(html.includes(`await init({ module_or_path: './app_bg.wasm?v=${patchedHash}' });`), html);
        assert.ok(!html.includes(unpatchedHash), html);

        // 5. Corrupt app_bg.wasm fails loudly and leaves existing $out completely untouched.
        const goodAppJs = readFileSync(join(ws.out, 'app.js'), 'utf8');
        const goodAppWasm = readFileSync(join(ws.out, 'app_bg.wasm'));
        writeFileSync(unpatchedWasmPath, Buffer.from('\x00asm\x01\x00\x00\x00\x02\x05\x01', 'latin1'));
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            }),
            /truncated wasm section|invalid wasm/,
        );
        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), goodAppJs);
        assert.deepEqual(readFileSync(join(ws.out, 'app_bg.wasm')), goodAppWasm);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--help documents --opt-level, --opt-by, and --split and rejects invalid flag combinations', () => {
    const out = execFileSync('bash', [SCRIPT, '--help'], { encoding: 'utf8' });
    assert.match(out, /--opt-level\b/);
    assert.match(out, /--opt-by\b/);
    assert.match(out, /--split\b/);

    const ws = makeStubWorkspace();
    try {
        for (const [args, pattern] of [
            [['demo', '--opt-level', '2'], /invalid --opt-level: 2/],
            [['demo', '--opt-by', 'gzip'], /invalid --opt-by: gzip/],
            [['demo', '--opt-by', 'brotli', '--opt-level', 'z'], /--opt-by brotli cannot be combined with --opt-level/],
            [['demo', '--opt-by', 'raw', '--opt-level', 'z'], /--opt-by raw cannot be combined with --opt-level/],
            [['demo', '--split', '--dev'], /--split is release-only and cannot be combined with --dev/],
            [['demo', '--webgl-lto', 'full'], /invalid --webgl-lto: full/],
            [['demo', '--keep-chunks', '-1'], /invalid --keep-chunks: -1/],
        ]) {
            assert.throws(
                () => execFileSync('bash', [SCRIPT, ...args, '--no-html', '--out', ws.out], {
                    cwd: ws.dir,
                    env: ws.env,
                    stdio: 'pipe',
                }),
                pattern,
            );
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--opt-level z|s|3|none and --opt-by brotli select the smallest brotli output on standard release builds', async () => {
    const { measureBrotliSize } = await import('./wasm-size-report.mjs');
    const ws = makeStubWorkspace();
    try {
        const encodeU32 = (n) => {
            const out = [];
            let v = n >>> 0;
            do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
            return out;
        };
        const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
        const makePayloadWasm = (payload) => new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSec(11, payload),
        ]);

        // Deterministic pseudo-random high-entropy bytes (smaller raw, LARGER brotli)
        const highEntropy = (len, seed) => {
            const out = new Array(len);
            let s = seed >>> 0;
            for (let i = 0; i < len; i++) {
                s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
                out[i] = (s >>> 24) & 0xff;
            }
            return out;
        };
        const rawWasm = makePayloadWasm(highEntropy(260, 11));
        const ozWasm = makePayloadWasm(highEntropy(220, 22)); // smaller raw than rawWasm, but high entropy
        const osWasm = makePayloadWasm(new Array(300).fill(0x41)); // larger raw, TINY brotli!
        const o3Wasm = makePayloadWasm(highEntropy(250, 33));

        assert.ok(ozWasm.length < osWasm.length, 'fixture sanity: -Oz is smaller raw than -Os');
        assert.ok(measureBrotliSize(osWasm) < measureBrotliSize(ozWasm), 'fixture sanity: -Os wins brotli');
        assert.ok(measureBrotliSize(osWasm) < measureBrotliSize(rawWasm), 'fixture sanity: -Os beats raw brotli');

        const rawPath = join(ws.dir, 'raw.wasm');
        const ozPath = join(ws.dir, 'oz.wasm');
        const osPath = join(ws.dir, 'os.wasm');
        const o3Path = join(ws.dir, 'o3.wasm');
        writeFileSync(rawPath, rawWasm);
        writeFileSync(ozPath, ozWasm);
        writeFileSync(osPath, osWasm);
        writeFileSync(o3Path, o3Wasm);

        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=; out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
cp "${toPosix(rawPath)}" "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        const optLog = join(ws.dir, 'wasm-opt.log');
        const wasmOptPath = join(ws.dir, 'bin', 'wasm-opt');
        writeFileSync(
            wasmOptPath,
            `#!/usr/bin/env bash
set -euo pipefail
level=""
out_file=""
while (($#)); do
    case "$1" in
        -Oz|-Os|-O3) level="$1"; shift ;;
        -o) out_file="$2"; shift 2 ;;
        *) shift ;;
    esac
done
printf '%s\\n' "$level" >> "${toPosix(optLog)}"
case "$level" in
    -Oz) cp "${toPosix(ozPath)}" "$out_file" ;;
    -Os) cp "${toPosix(osPath)}" "$out_file" ;;
    -O3) cp "${toPosix(o3Path)}" "$out_file" ;;
    *) echo "unexpected opt level: $level" >&2; exit 1 ;;
esac
`,
        );
        chmodSync(wasmOptPath, 0o755);

        // 1) --opt-level s runs -Os directly
        execFileSync('bash', [SCRIPT, 'demo', '--opt-level', 's', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.deepEqual(readFileSync(optLog, 'utf8').trim().split(/\r?\n/), ['-Os']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), osWasm);

        // 2) --opt-level 3 runs -O3 directly
        writeFileSync(optLog, '');
        execFileSync('bash', [SCRIPT, 'demo', '--opt-level=3', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.deepEqual(readFileSync(optLog, 'utf8').trim().split(/\r?\n/), ['-O3']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), o3Wasm);

        // 3) --size --opt-level none skips wasm-opt completely
        writeFileSync(optLog, '');
        execFileSync('bash', [SCRIPT, 'demo', '--size', '--opt-level', 'none', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(readFileSync(optLog, 'utf8').trim(), '');
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawWasm);

        // 4) --opt-by brotli trials -Oz, -Os, -O3 + raw and keeps -Os (smallest brotli despite larger raw)
        writeFileSync(optLog, '');
        execFileSync('bash', [SCRIPT, 'demo', '--opt-by', 'brotli', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.deepEqual(readFileSync(optLog, 'utf8').trim().split(/\r?\n/), ['-Oz', '-Os', '-O3']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), osWasm);

        // 5) When unoptimized raw bytes beat all wasm-opt candidates in brotli, keeps raw bytes untouched
        const tinyBrotliRaw = makePayloadWasm(new Array(280).fill(0x2a));
        writeFileSync(rawPath, tinyBrotliRaw);
        writeFileSync(osPath, makePayloadWasm(highEntropy(240, 44)));
        assert.ok(measureBrotliSize(tinyBrotliRaw) < measureBrotliSize(ozWasm));
        assert.ok(measureBrotliSize(tinyBrotliRaw) < measureBrotliSize(o3Wasm));
        writeFileSync(optLog, '');
        execFileSync('bash', [SCRIPT, 'demo', '--opt-by=brotli', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.deepEqual(readFileSync(optLog, 'utf8').trim().split(/\r?\n/), ['-Oz', '-Os', '-O3']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), tinyBrotliRaw);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--split builds with --size + relocs, runs rune split + main-only wasm-bindgen, optimizes per chunk by brotli, finalizes manifest, emits chunk-loader.js + main-only modulepreload, and reports per-chunk sizes', async () => {
    const { measureBrotliSize } = await import('./wasm-size-report.mjs');
    const ws = makeStubWorkspace();
    try {
        const encodeU32 = (n) => {
            const out = [];
            let v = n >>> 0;
            do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
            return out;
        };
        const encodeStr = (s) => { const b = [...new TextEncoder().encode(s)]; return [...encodeU32(b.length), ...b]; };
        const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
        const makeWasm = (dataByteLen, fillOrEntropy, customName = null, customBody = null) => {
            let payload;
            if (typeof fillOrEntropy === 'number') {
                payload = new Array(dataByteLen).fill(fillOrEntropy);
            } else {
                payload = new Array(dataByteLen);
                let s = fillOrEntropy.seed >>> 0;
                for (let i = 0; i < dataByteLen; i++) {
                    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
                    payload[i] = (s >>> 24) & 0xff;
                }
            }
            const extra = customName
                ? encodeSec(0, [...encodeStr(customName), ...new TextEncoder().encode(customBody)])
                : [];
            return new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0, ...encodeSec(11, payload), ...extra]);
        };

        const encodeNameSection = (entries) => {
            const sub = [...encodeU32(entries.length)];
            for (const [idx, nm] of entries) {
                sub.push(...encodeU32(idx), ...encodeStr(nm));
            }
            return encodeSec(0, [...encodeStr('name'), 1, ...encodeU32(sub.length), ...sub]);
        };

        // Pre-opt fixtures:
        // - main: high entropy raw -> -Os produces tiny-brotli payload
        // - shared: tiny-brotli stripped payload, PLUS a bulky high-entropy name section in pre-opt!
        //   Stripping chunk names BEFORE brotli measurement ensures unoptimized ('none') wins over
        //   entropy-alt even though pre-opt with names had much larger brotli size.
        // - settings: high entropy raw -> -Oz produces tiny-brotli payload
        const mainPre = makeWasm(240, { seed: 101 });
        const sharedStripped = makeWasm(300, 0x11);
        const bulkyNameEntries = Array.from({ length: 40 }, (_, i) => [
            i,
            `rune::chunk::symbol_${i}_${((i * 2654435761) >>> 0).toString(16)}_${((i * 1597334677) >>> 0).toString(36)}`,
        ]);
        const sharedPreWithNames = new Uint8Array([...sharedStripped, ...encodeNameSection(bulkyNameEntries)]);
        const settingsPre = makeWasm(260, { seed: 202 });

        const mainOs = makeWasm(280, 0x22);
        const settingsOz = makeWasm(290, 0x33);
        const entropyAlt = makeWasm(230, { seed: 303 });

        assert.ok(measureBrotliSize(mainOs) < measureBrotliSize(mainPre));
        assert.ok(measureBrotliSize(sharedStripped) < measureBrotliSize(entropyAlt));
        assert.ok(measureBrotliSize(sharedPreWithNames) > measureBrotliSize(entropyAlt), 'bulky name section would skew brotli if not stripped first');
        assert.ok(measureBrotliSize(settingsOz) < measureBrotliSize(settingsPre));

        const fixturesDir = join(ws.dir, 'fixtures');
        mkdirSync(fixturesDir, { recursive: true });
        writeFileSync(join(fixturesDir, 'main-pre.wasm'), mainPre);
        writeFileSync(join(fixturesDir, 'shared-pre.wasm'), sharedPreWithNames);
        writeFileSync(join(fixturesDir, 'settings-pre.wasm'), settingsPre);
        writeFileSync(join(fixturesDir, 'main-os.wasm'), mainOs);
        writeFileSync(join(fixturesDir, 'settings-oz.wasm'), settingsOz);
        writeFileSync(join(fixturesDir, 'entropy-alt.wasm'), entropyAlt);

        const cargoEnvLog = join(ws.dir, 'cargo-env.log');
        const splitEnvLog = join(ws.dir, 'split-env.log');
        const splitLog = join(ws.dir, 'rune-split.log');
        const bindgenLog = join(ws.dir, 'bindgen.log');
        const bindgenArgsLog = join(ws.dir, 'bindgen-args.log');
        const optLog = join(ws.dir, 'wasm-opt.log');

        // Stub cargo supporting `metadata`, `build`, and `run -p rune-cli -- split ...`
        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const stubMeta = JSON.stringify({
            workspace_root: ws.dir,
            target_directory: join(ws.dir, 'target'),
            packages: [
                {
                    name: 'demo',
                    manifest_path: join(ws.dir, 'Cargo.toml'),
                    dependencies: [],
                    targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
                },
                {
                    name: 'rune-cli',
                    manifest_path: join(ws.dir, 'Cargo.toml'),
                    dependencies: [],
                    targets: [{ name: 'rune', kind: ['bin'], crate_types: ['bin'] }],
                },
            ],
        });

        writeFileSync(
            cargoPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" ]]; then
    cat <<'JSON'
${stubMeta}
JSON
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then
    {
        env | grep -E '^(CARGO_PROFILE_RELEASE_|CARGO_ENCODED_RUSTFLAGS=|RUSTFLAGS=)' | sort || true
    } > "${toPosix(cargoEnvLog)}"
    artifact_dir="${toPosix(join(ws.dir, 'target'))}/wasm32-unknown-unknown/release"
    mkdir -p "$artifact_dir"
    printf '\\0asm\\1\\0\\0\\0' > "$artifact_dir/demo.wasm"
    : > "$artifact_dir/demo.d"
    exit 0
fi
if [[ "\${1:-}" == "run" ]]; then
    printf '%s\\n' "$*" >> "${toPosix(splitLog)}"
    printf 'RUSTFLAGS=%s\\nCARGO_ENCODED_RUSTFLAGS=%s\\n' "\${RUSTFLAGS:-}" "\${CARGO_ENCODED_RUSTFLAGS:-}" >> "${toPosix(splitEnvLog)}"
    # Strip up to '-- split'
    while (($#)) && [[ "$1" != "split" ]]; do shift; done
    shift # drop 'split'
    if [[ "\${1:-}" == "--finalize-manifest" ]]; then
        echo "rune split: finalized manifest in $2 (build updated)"
        stage="$2"
        python3 - "$stage" <<'PY'
import hashlib, json, pathlib, sys
stage = pathlib.Path(sys.argv[1])
manifest_path = stage / "split-manifest.json"
m = json.loads(manifest_path.read_text(encoding="utf-8"))

def hash_hex(name, data):
    return hashlib.sha256(name.encode("utf-8") + b"\\0" + data).hexdigest()

def encode_u32(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            b |= 0x80
        out.append(b)
        if not n:
            break
    return bytes(out)

main_path = stage / m["main"]["file"]
main_bytes = main_path.read_bytes()
main_hash = hash_hex("main", main_bytes)

def rehash_chunk(entry):
    old_path = stage / entry["file"]
    data = old_path.read_bytes()
    h = hash_hex(entry["name"], data)
    new_file = f"{entry['name']}.{h[:12]}.wasm"
    if new_file != entry["file"]:
        old_path.rename(stage / new_file)
    entry["file"] = new_file
    entry["hash"] = h
    entry["raw_bytes"] = len(data)
    entry["brotli_bytes"] = None
    return h

entries = [("main", main_hash)]
if m.get("shared"):
    entries.append(("shared", rehash_chunk(m["shared"])))
for c in m["chunks"]:
    entries.append((c["name"], rehash_chunk(c)))

bid_hasher = hashlib.sha256()
for k, h in entries:
    bid_hasher.update(f"{k}\\0{h}\\n".encode("utf-8"))
build_id = bid_hasher.hexdigest()[:16]

# Stamp rune_build_id custom section into main.wasm
sec_name = b"rune_build_id"
sec_payload = encode_u32(len(sec_name)) + sec_name + build_id.encode("ascii")
stamped = main_bytes + b"\\x00" + encode_u32(len(sec_payload)) + sec_payload
main_path.write_bytes(stamped)

m["build_id"] = build_id
m["main"]["hash"] = main_hash
m["main"]["raw_bytes"] = len(stamped)
m["main"]["brotli_bytes"] = None
manifest_path.write_text(json.dumps(m, indent=2) + "\\n", encoding="utf-8")
PY
        exit 0
    fi
    # Pre-opt split: <input> --out-dir <stage> --pre-opt
    out_dir=""
    while (($#)); do
        case "$1" in
            --out-dir) out_dir="$2"; shift 2 ;;
            *) shift ;;
        esac
    done
    mkdir -p "$out_dir"
    cp "${toPosix(join(fixturesDir, 'main-pre.wasm'))}" "$out_dir/main.wasm"
    cp "${toPosix(join(fixturesDir, 'shared-pre.wasm'))}" "$out_dir/shared.000000000001.wasm"
    cp "${toPosix(join(fixturesDir, 'settings-pre.wasm'))}" "$out_dir/settings.000000000002.wasm"
    cat > "$out_dir/split-manifest.json" <<'MANIFEST'
{
  "build_id": "0000000000000000",
  "main": { "file": "main.wasm", "hash": "0000000000000000000000000000000000000000000000000000000000000000", "raw_bytes": 1, "brotli_bytes": null },
  "shared": { "name": "shared", "file": "shared.000000000001.wasm", "hash": "1111111111111111111111111111111111111111111111111111111111111111", "raw_bytes": 1, "brotli_bytes": null, "imports": ["main"], "split_points": [] },
  "chunks": [
    { "name": "settings", "file": "settings.000000000002.wasm", "hash": "2222222222222222222222222222222222222222222222222222222222222222", "raw_bytes": 1, "brotli_bytes": null, "imports": ["main", "shared"], "split_points": ["rune_split_settings"] }
  ]
}
MANIFEST
    echo "rune split: wrote main.wasm + 2 chunks into $out_dir"
    exit 0
fi
echo "unexpected cargo args: $*" >&2
exit 1
`,
        );
        chmodSync(cargoPath, 0o755);

        // Stub wasm-bindgen emitting app.js with ONE snippet import and logging every invocation
        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
printf '%s\\n' "$*" >> "${toPosix(bindgenArgsLog)}"
out_dir=; out_name=; in_wasm=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        --target) shift 2 ;;
        --*) shift ;;
        *) in_wasm=$1; shift ;;
    esac
done
printf '%s\\n' "$in_wasm" >> "${toPosix(bindgenLog)}"
mkdir -p "$out_dir/snippets/rune-web-1234567890abcdef/js"
printf 'export function bridge() { return 42; }\\n' > "$out_dir/snippets/rune-web-1234567890abcdef/js/bridge.js"
printf "import { bridge } from './snippets/rune-web-1234567890abcdef/js/bridge.js';\\nexport default async function init() { return { bridge }; }\\n" > "$out_dir/\${out_name}.js"
cp "$in_wasm" "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        // Stub wasm-opt that produces per-artifact brotli winners:
        // - app_bg.wasm -> -Os wins
        // - shared.*.wasm -> none (raw) wins
        // - settings.*.wasm -> -Oz wins
        const wasmOptPath = join(ws.dir, 'bin', 'wasm-opt');
        writeFileSync(
            wasmOptPath,
            `#!/usr/bin/env bash
set -euo pipefail
level=""; out_file=""; in_file=""
while (($#)); do
    case "$1" in
        -Oz|-Os|-O3) level="$1"; shift ;;
        -o) out_file="$2"; shift 2 ;;
        -*) shift ;;
        *) in_file="$1"; shift ;;
    esac
done
base=$(basename "$in_file")
printf '%s %s\\n' "$base" "$level" >> "${toPosix(optLog)}"
if [[ "$base" == app_bg.wasm && "$level" == "-Os" ]]; then
    cp "${toPosix(join(fixturesDir, 'main-os.wasm'))}" "$out_file"
elif [[ "$base" == settings.* && "$level" == "-Oz" ]]; then
    cp "${toPosix(join(fixturesDir, 'settings-oz.wasm'))}" "$out_file"
else
    cp "${toPosix(join(fixturesDir, 'entropy-alt.wasm'))}" "$out_file"
fi
`,
        );
        chmodSync(wasmOptPath, 0o755);

        const cleanEnv = { ...ws.env };
        for (const k of Object.keys(cleanEnv)) {
            if (k.startsWith('CARGO_PROFILE_RELEASE_') || k === 'RUSTFLAGS' || k === 'CARGO_ENCODED_RUSTFLAGS') delete cleanEnv[k];
        }

        const jsonOut = execFileSync(
            'bash',
            [SCRIPT, 'demo', '--split', '--opt-by', 'brotli', '--report-json', '--out', ws.out],
            { cwd: ws.dir, env: cleanEnv, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
        );

        // 1. Cargo received --size preset + --cfg rune_wasm_split + -C link-arg=--emit-relocs via CARGO_ENCODED_RUSTFLAGS
        const cargoEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_OPT_LEVEL=z/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_LTO=fat/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_PANIC=abort/);
        assert.doesNotMatch(cargoEnv, /^RUSTFLAGS=/m);
        const encodedLine = cargoEnv.split(/\r?\n/).find((l) => l.startsWith('CARGO_ENCODED_RUSTFLAGS='));
        assert.ok(encodedLine, `expected CARGO_ENCODED_RUSTFLAGS in cargo env: ${cargoEnv}`);
        const encodedFlags = encodedLine.slice('CARGO_ENCODED_RUSTFLAGS='.length).split('\x1f');
        const hasFlagPair = (a, b) => encodedFlags.some((flag, i) => flag === a && encodedFlags[i + 1] === b);
        assert.ok(hasFlagPair('--cfg', 'rune_wasm_split'), `missing --cfg rune_wasm_split: ${JSON.stringify(encodedFlags)}`);
        assert.ok(hasFlagPair('-C', 'link-arg=--emit-relocs'), `missing -C link-arg=--emit-relocs: ${JSON.stringify(encodedFlags)}`);
        assert.ok(hasFlagPair('-C', 'link-arg=--no-merge-data-segments'), `missing -C link-arg=--no-merge-data-segments: ${JSON.stringify(encodedFlags)}`);

        // 2. rune split invoked twice (pre-opt then --finalize-manifest) and did NOT inherit wasm-only flags
        const splitCalls = readFileSync(splitLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(splitCalls.length, 2);
        assert.match(splitCalls[0], /run -p rune-cli -- split .* --out-dir .* --pre-opt/);
        assert.match(splitCalls[1], /run -p rune-cli -- split --finalize-manifest /);
        const splitEnv = readFileSync(splitEnvLog, 'utf8');
        assert.ok(!splitEnv.includes('rune_wasm_split'), `host rune-cli must not inherit --cfg rune_wasm_split: ${splitEnv}`);
        assert.ok(!splitEnv.includes('--emit-relocs'), `host rune-cli must not inherit --emit-relocs: ${splitEnv}`);
        assert.ok(!splitEnv.includes('--no-merge-data-segments'), `host rune-cli must not inherit --no-merge-data-segments: ${splitEnv}`);

        // 3. wasm-bindgen invoked EXACTLY ONCE on main.wasm only with --keep-lld-exports, and snippets live once in snippets/
        const bindgenCalls = readFileSync(bindgenLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(bindgenCalls.length, 1);
        assert.match(bindgenCalls[0], /main\.wasm$/);
        const bindgenArgs = readFileSync(bindgenArgsLog, 'utf8');
        assert.match(bindgenArgs, /--keep-lld-exports/);
        const snippetDirs = readdirSync(join(ws.out, 'snippets'));
        assert.equal(snippetDirs.length, 1);

        // 4. wasm-opt trialed -Oz/-Os/-O3 on main, shared, and settings
        const optLines = readFileSync(optLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(optLines.length, 9);

        // 5. Finalized split-manifest.json & content-hashed post-opt chunks exist on disk
        const manifest = JSON.parse(readFileSync(join(ws.out, 'split-manifest.json'), 'utf8'));
        assert.equal(manifest.main.file, 'app_bg.wasm');
        assert.match(manifest.build_id, /^[0-9a-f]{16}$/);
        assert.match(manifest.main.sha256, /^[0-9a-f]{64}$/);
        assert.ok(manifest.main.brotli_bytes > 0);
        assert.equal(manifest.shared.name, 'shared');
        assert.notEqual(manifest.shared.file, 'shared.000000000001.wasm');
        assert.match(manifest.shared.sha256, /^[0-9a-f]{64}$/);
        assert.ok(existsSync(join(ws.out, manifest.shared.file)));
        // sharedPreWithNames was stripped BEFORE brotli trial so stripped unoptimized bytes won!
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, manifest.shared.file))), sharedStripped);
        assert.equal(manifest.chunks.length, 1);
        assert.equal(manifest.chunks[0].name, 'settings');
        assert.notEqual(manifest.chunks[0].file, 'settings.000000000002.wasm');
        assert.match(manifest.chunks[0].sha256, /^[0-9a-f]{64}$/);
        assert.ok(existsSync(join(ws.out, manifest.chunks[0].file)));
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, manifest.chunks[0].file))), settingsOz);

        // app_bg.wasm starts with mainOs bytes and has stamped rune_build_id custom section
        const shippedMain = readFileSync(join(ws.out, 'app_bg.wasm'));
        assert.ok(shippedMain.includes(Buffer.from('rune_build_id')));
        assert.ok(shippedMain.includes(Buffer.from(manifest.build_id)));

        // 6. chunk-loader.js exists and remains unstamped (`const SPLIT_MANIFEST = null;`)
        const loaderJs = readFileSync(join(ws.out, 'chunk-loader.js'), 'utf8');
        assert.match(loaderJs, /window\.__runeSplitLoad|SPLIT_LOAD_GLOBAL = '__runeSplitLoad'/);
        assert.ok(loaderJs.includes('const SPLIT_MANIFEST = null;'), 'chunk-loader.js must stay unstamped');

        // 7. index.html has <link rel="modulepreload"> strictly for main entry + manifest (NO chunks!) and awaits compileMain + getManifest before init()
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.match(html, /<link rel="modulepreload" href="\.\/app\.js\?v=[0-9a-f]{16}">/);
        assert.match(html, /<link rel="modulepreload" href="\.\/chunk-loader\.js\?v=[0-9a-f]{16}">/);
        assert.match(html, /<link rel="preload" as="fetch" href="\.\/app_bg\.wasm\?v=[0-9a-f]{16}" crossorigin>/);
        assert.match(html, /<link rel="preload" as="fetch" href="\.\/split-manifest\.json\?v=[0-9a-f]{16}" crossorigin>/);
        assert.match(html, /createSplitLoader\(\{ manifestUrl: '\.\/split-manifest\.json\?v=[0-9a-f]{16}' \}\)/);
        assert.match(html, /Promise\.all\(\[\s*splitLoader\.compileMain\('\.\/app_bg\.wasm\?v=[0-9a-f]{16}'\),\s*splitLoader\.getManifest\(\)/);
        assert.match(html, /bindMain\(mainExports, \{ mainModule \}\)/);
        assert.ok(!html.includes(manifest.shared.file), 'index.html must not preload shared chunk');
        assert.ok(!html.includes(manifest.chunks[0].file), 'index.html must not preload feature chunks');

        // 8. --report-json stdout is pure valid JSON (despite rune split printing status lines) and includes per-chunk breakdown
        const report = JSON.parse(jsonOut);
        assert.equal(report.split.build_id, manifest.build_id);
        assert.equal(report.split.main.file, 'app_bg.wasm');
        assert.equal(report.split.shared.file, manifest.shared.file);
        assert.equal(report.split.shared.sizes.raw, sharedStripped.length);
        assert.ok(report.split.shared.sizes.brotli > 0);
        assert.equal(report.split.chunks[0].name, 'settings');
        assert.equal(report.split.chunks[0].file, manifest.chunks[0].file);
        assert.equal(report.split.chunks[0].sizes.raw, settingsOz.length);
        assert.ok(report.split.chunks[0].sizes.brotli > 0);
        assert.equal(report.split.totals.module_count, 3);

        // 9. Switching back from --split to a standard build prunes split artifacts, keeps user files, and omits split report
        writeFileSync(join(ws.out, 'user-note.txt'), 'keep me');
        const nonSplitJsonOut = execFileSync(
            'bash',
            [SCRIPT, 'demo', '--report-json', '--out', ws.out],
            { cwd: ws.dir, env: cleanEnv, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
        );
        const nonSplitReport = JSON.parse(nonSplitJsonOut);
        assert.equal('split' in nonSplitReport, false, 'non-split --report-json must not include split section');
        assert.equal(existsSync(join(ws.out, 'user-note.txt')), true);
        assert.equal(existsSync(join(ws.out, 'chunk-loader.js')), false);
        assert.equal(existsSync(join(ws.out, 'split-manifest.json')), false);
        assert.equal(existsSync(join(ws.out, manifest.shared.file)), false);
        assert.equal(existsSync(join(ws.out, manifest.chunks[0].file)), false);
        const nonSplitHtml = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(!nonSplitHtml.includes('modulepreload'), 'non-split index.html stays unchanged');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-chunk-loader.mjs verifies main rune_build_id fail-closed, verifies chunk integrity without chunk build_id, binds V8 exports, and enforces end-to-end deadlines', async () => {
    const { createSplitLoader, SplitLoadError } = await import('./web-chunk-loader.mjs');

    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
        return out;
    };
    const encodeStr = (s) => { const b = [...new TextEncoder().encode(s)]; return [...encodeU32(b.length), ...b]; };
    const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
    const encodeCustom = (name, text) => encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);
    const sha256Full = (bytes) => createHash('sha256').update(bytes).digest('hex');

    // 1) main.wasm: exports memory, __indirect_function_table, __stack_pointer, add_ten; optionally stamped with rune_build_id
    const makeMainWasm = (buildId = null) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(4, [1, 0x70, 0x00, 4]),
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(6, [1, 0x7f, 0x01, 0x41, ...encodeU32(1024), 0x0b]),
        ...encodeSec(7, [
            4,
            ...encodeStr('memory'), 0x02, 0,
            ...encodeStr('__indirect_function_table'), 0x01, 0,
            ...encodeStr('__stack_pointer'), 0x03, 0,
            ...encodeStr('add_ten'), 0x00, 0,
        ]),
        ...encodeSec(10, [1, 7, 0, 0x20, 0, 0x41, 10, 0x6a, 0x0b]),
        ...(buildId ? encodeCustom('rune_build_id', buildId) : []),
    ]);

    // 2) Untouched shared.wasm and settings.wasm: NO global rune_build_id section (matching #7555 immutable chunks!)
    const sharedWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(2, [
            2,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('m'), ...encodeStr('add_ten'), 0x00, 0,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('shared_double'), 0x00, 1]),
        ...encodeSec(10, [1, 9, 0, 0x20, 0, 0x10, 0, 0x41, 2, 0x6c, 0x0b]),
    ]);

    const settingsWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(2, [
            5,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('m'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('m'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('m'), ...encodeStr('add_ten'), 0x00, 0,
            ...encodeStr('h'), ...encodeStr('shared_double'), 0x00, 0,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('run'), 0x00, 2]),
        ...encodeSec(10, [1, 9, 0, 0x20, 0, 0x10, 1, 0x41, 1, 0x6a, 0x0b]),
    ]);

    const mainWasmGood = makeMainWasm('0123456789abcdef');
    const mainWasmStale = makeMainWasm('fedcba9876543210');
    const mainWasmMissingId = makeMainWasm(null);

    const manifest = {
        build_id: '0123456789abcdef',
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: mainWasmGood.length, brotli_bytes: null },
        shared: {
            name: 'shared',
            file: 'shared.111111111111.wasm',
            hash: '1'.repeat(64),
            sha256: sha256Full(sharedWasm),
            raw_bytes: sharedWasm.length,
            brotli_bytes: null,
            imports: ['main'],
            split_points: [],
        },
        chunks: [
            {
                name: 'settings',
                file: 'settings.222222222222.wasm',
                hash: '2'.repeat(64),
                sha256: sha256Full(settingsWasm),
                raw_bytes: settingsWasm.length,
                brotli_bytes: null,
                imports: ['main', 'shared'],
                split_points: ['open_settings'],
            },
            {
                name: 'tampered_chunk',
                file: 'tampered_chunk.333333333333.wasm',
                hash: '3'.repeat(64),
                sha256: 'f'.repeat(64),
                raw_bytes: settingsWasm.length,
                brotli_bytes: null,
                imports: ['main', 'shared'],
                split_points: [],
            },
            {
                name: 'hung_headers',
                file: 'hung_headers.444444444444.wasm',
                hash: '4'.repeat(64),
                raw_bytes: settingsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
            {
                name: 'stalled_body',
                file: 'stalled_body.555555555555.wasm',
                hash: '5'.repeat(64),
                raw_bytes: settingsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };

    const fetchCounts = new Map();
    let failFirstSettings = false;
    const mockFetch = async (url, init) => {
        fetchCounts.set(url, (fetchCounts.get(url) ?? 0) + 1);
        if (url.endsWith('hung_headers.444444444444.wasm')) {
            return new Promise((_, reject) => {
                init?.signal?.addEventListener('abort', () => reject(new Error('aborted')));
            });
        }
        if (url.endsWith('stalled_body.555555555555.wasm')) {
            return {
                ok: true,
                status: 200,
                headers: new Headers({ 'content-type': 'application/wasm' }),
                arrayBuffer() {
                    return new Promise(() => {}); // headers succeeded, body stalls forever
                },
            };
        }
        if (url.endsWith('settings.222222222222.wasm') && failFirstSettings) {
            failFirstSettings = false;
            return { ok: false, status: 503, headers: new Headers() };
        }
        const bytes = url.endsWith('app_bg.wasm')
            ? mainWasmGood
            : url.endsWith('shared.111111111111.wasm')
                ? sharedWasm
                : settingsWasm;
        return {
            ok: true,
            status: 200,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            async arrayBuffer() {
                return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
            },
        };
    };

    const fakeWindow = {};
    const loader = createSplitLoader({
        global: fakeWindow,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: mockFetch,
    });
    assert.equal(typeof fakeWindow.__runeSplitLoad, 'function');

    // 1) Stalled mainReady (before bindMain is ever called) fetches settings + shared eagerly and settles with SplitLoadError(TIMEOUT)
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('settings', { timeoutMs: 40 }),
        (err) => err instanceof SplitLoadError && err.code === 'TIMEOUT',
    );
    assert.equal(fetchCounts.get('https://example.test/app/settings.222222222222.wasm'), 1);
    assert.equal(fetchCounts.get('https://example.test/app/shared.111111111111.wasm'), 1);
    loader.reset();
    fetchCounts.clear();
    failFirstSettings = true;

    // 2) compileMain + bindMain with matching main rune_build_id publishes __runeBuildId
    const mainModule = await loader.compileMain('https://example.test/app/app_bg.wasm');
    const mainInst = await WebAssembly.instantiate(mainModule);
    loader.bindMain(mainInst.exports, { mainModule });
    assert.equal(fakeWindow.__runeBuildId, manifest.build_id);

    // 3) First settings fetch fails with 503 -> SplitLoadError(FETCH, status=503)
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('settings'),
        (err) => err instanceof SplitLoadError && err.code === 'FETCH' && err.status === 503,
    );

    // 4) Concurrent retries share ONE fetch, load untouched shared + settings (no chunk build_id needed),
    //    return { exports, buildId } matching Rust bridge contract, and compute (5 + 10) * 2 + 1 = 31
    const [a, b] = await Promise.all([
        fakeWindow.__runeSplitLoad('settings'),
        fakeWindow.__runeSplitLoad('open_settings'),
    ]);
    assert.strictEqual(a, b);
    assert.equal(a.buildId, manifest.build_id);
    assert.equal(a.exports.run(5), 31);
    assert.equal(fakeWindow.__runeBuildId, manifest.build_id);
    assert.equal(fetchCounts.get('https://example.test/app/shared.111111111111.wasm'), 1);
    assert.equal(fetchCounts.get('https://example.test/app/settings.222222222222.wasm'), 2);

    // 5) Tampered chunk bytes (sha256 mismatch) fail closed with SplitLoadError(STALE)
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('tampered_chunk'),
        (err) => err instanceof SplitLoadError && err.code === 'STALE',
    );

    // 6) Pure-JS SHA-256 fallback when crypto.subtle is absent (e.g. non-HTTPS HTTP dev):
    //    verifies exact digest, accepts valid chunk, and rejects same-size tampered chunk
    const { sha256PureJs } = await import('./web-chunk-loader.mjs');
    for (const sample of [new Uint8Array([]), new TextEncoder().encode('abc'), new Uint8Array(200).fill(0x5a), settingsWasm]) {
        assert.equal(sha256PureJs(sample), sha256Full(sample));
    }
    const noSubtleWin = {};
    const noSubtleLoader = createSplitLoader({
        global: noSubtleWin,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: mockFetch,
        crypto: null,
    });
    noSubtleLoader.bindMain(mainInst.exports, { mainModule });
    const noSubtleRes = await noSubtleWin.__runeSplitLoad('settings');
    assert.equal(noSubtleRes.buildId, manifest.build_id);
    assert.equal(noSubtleRes.exports.run(5), 31);
    assert.equal(noSubtleWin.__runeBuildId, manifest.build_id);
    await assert.rejects(
        () => noSubtleWin.__runeSplitLoad('tampered_chunk'),
        (err) => err instanceof SplitLoadError && err.code === 'STALE',
    );
    noSubtleLoader.destroy();
    assert.equal('__runeBuildId' in noSubtleWin, false);

    // 7) Stalled fetch headers AND stalled response.arrayBuffer() body both settle with SplitLoadError(TIMEOUT)
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('hung_headers', { timeoutMs: 40 }),
        (err) => err instanceof SplitLoadError && err.code === 'TIMEOUT',
    );
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('stalled_body', { timeoutMs: 40 }),
        (err) => err instanceof SplitLoadError && err.code === 'TIMEOUT',
    );

    loader.destroy();
    assert.equal('__runeSplitLoad' in fakeWindow, false);
    assert.equal('__runeBuildId' in fakeWindow, false);

    // 7) Main wasm with mismatched rune_build_id fails closed with SplitLoadError(STALE)
    const staleMainMod = await WebAssembly.compile(mainWasmStale);
    const staleMainInst = await WebAssembly.instantiate(staleMainMod);
    const staleLoader = createSplitLoader({ global: {}, manifest, baseUrl: 'https://example.test/app', fetch: mockFetch });
    staleLoader.bindMain(staleMainInst.exports, { mainModule: staleMainMod });
    await assert.rejects(
        () => staleLoader.load('settings'),
        (err) => err instanceof SplitLoadError
            && err.code === 'STALE'
            && err.expected === '0123456789abcdef'
            && err.found === 'fedcba9876543210',
    );

    // 8) Main wasm MISSING rune_build_id fails closed with SplitLoadError(STALE, found=null)
    const missingIdMod = await WebAssembly.compile(mainWasmMissingId);
    const missingIdInst = await WebAssembly.instantiate(missingIdMod);
    const missingIdLoader = createSplitLoader({ global: {}, manifest, baseUrl: 'https://example.test/app', fetch: mockFetch });
    missingIdLoader.bindMain(missingIdInst.exports, { mainModule: missingIdMod });
    await assert.rejects(
        () => missingIdLoader.load('settings'),
        (err) => err instanceof SplitLoadError
            && err.code === 'STALE'
            && err.expected === '0123456789abcdef'
            && err.found === null,
    );
});

test('Python unit test suite scripts/web_build_snippets_tests.py passes', () => {
    const python = process.env.PYTHON || 'python3';
    const pyTests = resolve(fileURLToPath(new URL('./web_build_snippets_tests.py', import.meta.url)));
    execFileSync(python, ['-m', 'unittest', '-v', pyTests], { stdio: 'pipe' });
});

test('--split --dual-gpu builds both variants with tagged WebGL2 chunks, unstamped chunk-loader.js, --webgl-lto, chunk parity check, and dual --report-json (#8004/#8006)', async () => {
    const ws = makeStubWorkspace();
    try {
        const ltoLog = join(ws.dir, 'lto.log');
        const splitLog = join(ws.dir, 'split.log');
        const mismatchFlag = join(ws.dir, 'mismatch-chunks');
        const wasmPayload = (tag) => Buffer.concat([
            Buffer.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]),
            Buffer.from([0x00, tag.length + 5, 0x04, ...Buffer.from('note'), ...Buffer.from(tag)]),
        ]);
        const gpuMainWasm = wasmPayload('gpu-main');
        const glMainWasm = wasmPayload('gl-main-extra');
        const sharedWasm = wasmPayload('shared');
        const settingsWasm = wasmPayload('settings');

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        writeFileSync(
            cargoPath,
            origCargo.replace(
                'printf \'%s\\n\' "$@" >>',
                `printf 'LTO=%s ARGS=%s\\n' "\${CARGO_PROFILE_RELEASE_LTO:-}" "$*" >> "${toPosix(ltoLog)}"\nprintf '%s\\n' "$@" >>`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        const fakeRune = join(ws.dir, 'bin', 'rune');
        writeFileSync(
            fakeRune,
            `#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "${toPosix(splitLog)}"
shift # split
finalize_dir=
out_dir=
chunk_tag=
while (($#)); do
    case "$1" in
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir|-o) out_dir=$2; shift 2 ;;
        --chunk-tag) chunk_tag=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $finalize_dir ]]; then
    python3 - "$finalize_dir" "$chunk_tag" <<'PY'
import hashlib, json, os, pathlib, sys
stage = pathlib.Path(sys.argv[1])
expected_tag = sys.argv[2] or None
mpath = stage / "split-manifest.json"
m = json.loads(mpath.read_text(encoding="utf-8"))
if expected_tag is not None and m.get("chunk_tag") != expected_tag:
    sys.exit("tag mismatch")
tag = m.get("chunk_tag")
def h12(name, b):
    return hashlib.sha256((name + "\\0").encode() + b).hexdigest()[:12]
def fmt(name, d12):
    return f"{name}.{tag}.{d12}.wasm" if tag else f"{name}.{d12}.wasm"
def add_build_id(b, bid):
    sec = b"\\x0drune_build_id" + bid.encode()
    return b + b"\\x00" + bytes([len(sec)]) + sec
bid = hashlib.sha256(("bid:" + (tag or "webgpu") + ":" + str(len((stage / m["main"]["file"]).read_bytes()))).encode()).hexdigest()[:16]
m["build_id"] = bid
main_p = stage / m["main"]["file"]
main_b = add_build_id(main_p.read_bytes(), bid)
main_p.write_bytes(main_b)
m["main"]["raw_bytes"] = len(main_b)
for key in ("shared",):
    ent = m.get(key)
    if ent:
        p = stage / ent["file"]
        b = p.read_bytes()
        nf = fmt(ent["name"], h12(ent["name"], b))
        if nf != ent["file"]:
            os.replace(p, stage / nf)
            ent["file"] = nf
        ent["raw_bytes"] = len(b)
for ent in m.get("chunks") or []:
    p = stage / ent["file"]
    b = p.read_bytes()
    nf = fmt(ent["name"], h12(ent["name"], b))
    if nf != ent["file"]:
        os.replace(p, stage / nf)
        ent["file"] = nf
    ent["raw_bytes"] = len(b)
mpath.write_text(json.dumps(m, indent=2) + "\\n", encoding="utf-8")
PY
    exit 0
fi
mkdir -p "$out_dir"
python3 - "$out_dir" "$chunk_tag" "${toPosix(mismatchFlag)}" <<'PY'
import base64, json, pathlib, sys
out = pathlib.Path(sys.argv[1])
tag = sys.argv[2] or None
mismatch = pathlib.Path(sys.argv[3]).is_file()
main_b = base64.b64decode("${glMainWasm.toString('base64')}" if tag == "webgl" else "${gpuMainWasm.toString('base64')}")
shared_b = base64.b64decode("${sharedWasm.toString('base64')}")
settings_b = base64.b64decode("${settingsWasm.toString('base64')}")
def fname(name, suffix):
    return f"{name}.{tag}.{suffix}.wasm" if tag else f"{name}.{suffix}.wasm"
(out / "main.wasm").write_bytes(main_b)
sf = fname("shared", "000000000001")
cf = fname("settings", "000000000002")
(out / sf).write_bytes(shared_b)
(out / cf).write_bytes(settings_b)
chunks = [{"name": "settings", "file": cf, "hash": "2"*64, "raw_bytes": len(settings_b), "brotli_bytes": None, "imports": ["main", "shared"], "split_points": ["__rune_split_impl_settings"]}]
if tag == "webgl" and mismatch:
    ef = fname("extra_only", "000000000003")
    (out / ef).write_bytes(settings_b)
    chunks.append({"name": "extra_only", "file": ef, "hash": "3"*64, "raw_bytes": len(settings_b), "brotli_bytes": None, "imports": ["main"], "split_points": ["__rune_split_impl_extra"]})
man = {
    "build_id": "0000000000000001",
    "main": {"file": "main.wasm", "hash": "0"*64, "raw_bytes": len(main_b), "brotli_bytes": None},
    "shared": {"name": "shared", "file": sf, "hash": "1"*64, "raw_bytes": len(shared_b), "brotli_bytes": None, "imports": ["main"], "split_points": []},
    "chunks": chunks,
}
if tag:
    man["chunk_tag"] = tag
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`,
        );
        chmodSync(fakeRune, 0o755);

        const cleanEnv = { ...ws.env, RUNE_CLI: toPosix(fakeRune) };
        delete cleanEnv.CARGO_PROFILE_RELEASE_LTO;

        const buildRes = spawnSync(
            'bash',
            [SCRIPT, 'demo', '--split', '--dual-gpu', '--report-json', '--out', ws.out],
            { cwd: ws.dir, env: cleanEnv, encoding: 'utf8' },
        );
        assert.equal(buildRes.status, 0, buildRes.stderr);
        assert.match(buildRes.stderr, /--dual-gpu is deprecated/);
        const jsonOut = buildRes.stdout;

        // 1. Default --webgl-lto is thin under --split --dual-gpu while WebGPU stays fat.
        const ltoLines = readFileSync(ltoLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(ltoLines.length, 2);
        assert.match(ltoLines[0], /^LTO=fat /);
        assert.match(ltoLines[1], /^LTO=thin /);

        // 2. Both manifests exist with distinct build_ids and tagged WebGL2 chunks.
        const gpuMan = JSON.parse(readFileSync(join(ws.out, 'split-manifest.json'), 'utf8'));
        const glMan = JSON.parse(readFileSync(join(ws.out, 'split-manifest-webgl.json'), 'utf8'));
        assert.equal(gpuMan.main.file, 'app_bg.wasm');
        assert.equal(gpuMan.chunk_tag, undefined);
        assert.equal(glMan.main.file, 'app-webgl_bg.wasm');
        assert.equal(glMan.chunk_tag, 'webgl');
        assert.notEqual(gpuMan.build_id, glMan.build_id);
        assert.match(glMan.shared.file, /^shared\.webgl\.[0-9a-f]{12}\.wasm$/);
        assert.match(glMan.chunks[0].file, /^settings\.webgl\.[0-9a-f]{12}\.wasm$/);
        assert.ok(existsSync(join(ws.out, gpuMan.chunks[0].file)));
        assert.ok(existsSync(join(ws.out, glMan.chunks[0].file)));

        // 3. ONE unstamped chunk-loader.js and loader.js stamped with chunkLoader + per-variant manifests.
        const chunkLoaderSrc = readFileSync(join(ws.out, 'chunk-loader.js'), 'utf8');
        assert.ok(chunkLoaderSrc.includes('const SPLIT_MANIFEST = null;'));
        const loaderSrc = readFileSync(join(ws.out, 'loader.js'), 'utf8');
        const verMatch = loaderSrc.match(/const BUILD_VERSIONS = (\{[\s\S]*?\});/);
        assert.ok(verMatch, 'loader.js must stamp BUILD_VERSIONS');
        const stamped = JSON.parse(verMatch[1]);
        assert.equal(stamped.chunkLoader, sha256_16(join(ws.out, 'chunk-loader.js')));
        assert.equal(stamped.webgpu.manifest, sha256_16(join(ws.out, 'split-manifest.json')));
        assert.equal(stamped.webgl.manifest, sha256_16(join(ws.out, 'split-manifest-webgl.json')));

        // 4. index.html boots via bootRune() (not raw single-variant split script) and preloads loader, chunk-loader, and predicted variant only (no chunks).
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        const loaderHash = sha256_16(join(ws.out, 'loader.js'));
        assert.match(html, /bootRune\(\)/);
        assert.ok(html.includes(`<link rel="modulepreload" href="./loader.js?v=${loaderHash}">`), html);
        assert.ok(html.includes(`<link rel="modulepreload" href="./chunk-loader.js?v=${stamped.chunkLoader}">`), html);
        assert.ok(!html.includes(gpuMan.shared.file), 'dual-gpu split index.html must not preload shared chunk');
        assert.ok(!html.includes(gpuMan.chunks[0].file), 'dual-gpu split index.html must not preload feature chunks');
        assert.ok(!html.includes(glMan.shared.file), 'dual-gpu split index.html must not preload webgl shared chunk');
        assert.ok(!html.includes(glMan.chunks[0].file), 'dual-gpu split index.html must not preload webgl feature chunks');

        const inlineMatch = html.match(/<script>([\s\S]*?)<\/script>/);
        assert.ok(inlineMatch, 'dual-gpu split index.html must emit inline preload script');
        const runInline = (env) => {
            const links = [];
            const fn = new Function('WebAssembly', 'location', 'navigator', 'sessionStorage', 'localStorage', 'document', 'URLSearchParams', inlineMatch[1]);
            fn(
                env.WebAssembly,
                env.location ?? { search: '' },
                env.navigator ?? {},
                env.sessionStorage,
                env.localStorage,
                {
                    head: { appendChild(el) { links.push(el); } },
                    createElement() { return {}; },
                },
                URLSearchParams,
            );
            return links;
        };
        const validSplitWasm = { validate: () => true, compile: async () => ({}), instantiate: async () => ({}), Module: class {} };
        assert.deepEqual(runInline({ WebAssembly: undefined }), []);
        assert.deepEqual(
            runInline({ WebAssembly: validSplitWasm, navigator: { gpu: { requestAdapter: () => {} } } }),
            [
                { rel: 'modulepreload', href: `./app.js?v=${stamped.webgpu.js}` },
                { rel: 'preload', href: `./app_bg.wasm?v=${stamped.webgpu.wasm}`, as: 'fetch', crossOrigin: 'anonymous' },
                { rel: 'preload', href: `./split-manifest.json?v=${stamped.webgpu.manifest}`, as: 'fetch', crossOrigin: 'anonymous' },
            ],
        );
        assert.deepEqual(
            runInline({
                WebAssembly: validSplitWasm,
                navigator: { gpu: { requestAdapter: () => {} } },
                localStorage: { getItem: (k) => (k === 'rune:last-gpu-variant' ? 'webgl' : null) },
            }),
            [
                { rel: 'modulepreload', href: `./app-webgl.js?v=${stamped.webgl.js}` },
                { rel: 'preload', href: `./app-webgl_bg.wasm?v=${stamped.webgl.wasm}`, as: 'fetch', crossOrigin: 'anonymous' },
                { rel: 'preload', href: `./split-manifest-webgl.json?v=${stamped.webgl.manifest}`, as: 'fetch', crossOrigin: 'anonymous' },
            ],
        );

        // 5. --report-json includes both WebGPU top-level split and top-level webgl.split!
        const report = JSON.parse(jsonOut);
        assert.equal(report.split.build_id, gpuMan.build_id);
        assert.equal(report.webgl.split.build_id, glMan.build_id);
        assert.equal(report.webgl.split.chunks[0].file, glMan.chunks[0].file);

        // 6. --webgl-lto fat overrides default thin on WebGL2 variant.
        writeFileSync(ltoLog, '');
        execFileSync(
            'bash',
            [SCRIPT, 'demo', '--split', '--dual-gpu', '--webgl-lto', 'fat', '--no-html', '--out', ws.out],
            { cwd: ws.dir, env: cleanEnv, stdio: 'pipe' },
        );
        const fatLines = readFileSync(ltoLog, 'utf8').trim().split(/\r?\n/);
        assert.match(fatLines[0], /^LTO=fat /);
        assert.match(fatLines[1], /^LTO=fat /);

        // 7. Mismatched logical chunk sets between WebGPU and WebGL2 MUST fail the build.
        writeFileSync(mismatchFlag, '1');
        assert.throws(
            () => execFileSync(
                'bash',
                [SCRIPT, 'demo', '--split', '--dual-gpu', '--no-html', '--out', ws.out],
                { cwd: ws.dir, env: cleanEnv, stdio: 'pipe' },
            ),
            /split chunk sets differ/,
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--keep-chunks retains previous N split builds chunks and prunes everything when switching off --split (#8009)', () => {
    const ws = makeStubWorkspace();
    try {
        const revFile = join(ws.dir, 'rev');
        const fakeRune = join(ws.dir, 'bin', 'rune');
        writeFileSync(
            fakeRune,
            `#!/usr/bin/env bash
set -euo pipefail
shift
finalize_dir=
out_dir=
while (($#)); do
    case "$1" in
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir|-o) out_dir=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $finalize_dir ]]; then exit 0; fi
mkdir -p "$out_dir"
rev=$(cat "${toPosix(revFile)}")
python3 - "$out_dir" "$rev" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
rev = sys.argv[2]
wasm = b"\\x00asm\\x01\\x00\\x00\\x00"
h12 = (rev * 12)[:12]
cf = f"settings.{h12}.wasm"
(out / "main.wasm").write_bytes(wasm)
(out / cf).write_bytes(wasm)
man = {
    "build_id": (rev * 16)[:16],
    "main": {"file": "main.wasm", "hash": "0"*64, "raw_bytes": len(wasm), "brotli_bytes": None},
    "shared": None,
    "chunks": [{"name": "settings", "file": cf, "hash": "1"*64, "raw_bytes": len(wasm), "brotli_bytes": None, "imports": ["main"], "split_points": []}],
}
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`,
        );
        chmodSync(fakeRune, 0o755);
        const env = { ...ws.env, RUNE_CLI: toPosix(fakeRune) };

        // Release A -> B -> C with --keep-chunks 1
        writeFileSync(revFile, 'a');
        execFileSync('bash', [SCRIPT, 'demo', '--split', '--keep-chunks', '1', '--no-html', '--out', ws.out], { cwd: ws.dir, env });
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm')));

        writeFileSync(revFile, 'b');
        execFileSync('bash', [SCRIPT, 'demo', '--split', '--keep-chunks', '1', '--no-html', '--out', ws.out], { cwd: ws.dir, env });
        assert.ok(existsSync(join(ws.out, 'settings.bbbbbbbbbbbb.wasm')));
        assert.ok(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm')), 'previous build chunk A must be retained');

        writeFileSync(revFile, 'c');
        execFileSync('bash', [SCRIPT, 'demo', '--split', '--keep-chunks', '1', '--no-html', '--out', ws.out], { cwd: ws.dir, env });
        assert.ok(existsSync(join(ws.out, 'settings.cccccccccccc.wasm')));
        assert.ok(existsSync(join(ws.out, 'settings.bbbbbbbbbbbb.wasm')), 'previous build chunk B must be retained');
        assert.equal(existsSync(join(ws.out, 'settings.aaaaaaaaaaaa.wasm')), false, 'build chunk A must age out after N=1');

        // Switching off --split (even if --keep-chunks is passed) MUST prune ALL retained split chunks!
        execFileSync('bash', [SCRIPT, 'demo', '--keep-chunks', '2', '--no-html', '--out', ws.out], { cwd: ws.dir, env });
        assert.equal(existsSync(join(ws.out, 'settings.cccccccccccc.wasm')), false);
        assert.equal(existsSync(join(ws.out, 'settings.bbbbbbbbbbbb.wasm')), false);
        assert.equal(existsSync(join(ws.out, 'split-manifest.json')), false);
        assert.equal(existsSync(join(ws.out, '.rune-web-chunk-history.json')), false);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('hashes side assets, prepends plain-object __runeAssetUrls only when side assets exist, emits assets.json, and guards custom assets.json (#8010)', () => {
    const ws = makeStubWorkspace();
    try {
        // 1. Pre-existing untracked custom assets.json must fail closed without mutating $out.
        mkdirSync(ws.out, { recursive: true });
        writeFileSync(join(ws.out, 'assets.json'), '{"custom":true}\n');
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /refusing to overwrite existing custom .*assets\.json/,
        );
        assert.equal(readFileSync(join(ws.out, 'assets.json'), 'utf8'), '{"custom":true}\n');
        rmSync(join(ws.out, 'assets.json'));

        // 2. Build with ZERO side assets: app.js must NOT be prefixed with __runeAssetUrls, assets.json is emitted.
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const plainAppJs = readFileSync(join(ws.out, 'app.js'), 'utf8');
        assert.equal(plainAppJs.includes('__runeAssetUrls'), false, 'app.js must not get __runeAssetUrls when 0 side assets exist');
        const plainAssets = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.equal(plainAssets.schema, 'rune-web-assets-v1');
        assert.deepEqual(plainAssets.side_assets, {});
        assert.ok(plainAssets.files.some((f) => f.path === 'app.js' && f.kind === 'entry'));
        assert.ok(plainAssets.files.some((f) => f.path === 'app_bg.wasm' && f.kind === 'entry'));

        // 3. Build with highlights + mermaid + spell + math side assets (and --dual-gpu):
        //    all 5 are content-hashed, plain-object __runeAssetUrls is prepended to both app.js and app-webgl.js
        //    WITHOUT import.meta.url, and assets.json lists every hashed file!
        const hlDir = join(ws.dir, 'crates', 'rune-highlights', 'vendor');
        const hlSrc = join(ws.dir, 'crates', 'rune-highlights', 'src');
        const mmDir = join(ws.dir, 'crates', 'rune-mermaid', 'assets');
        const mmSrc = join(ws.dir, 'crates', 'rune-mermaid', 'src');
        const spDir = join(ws.dir, 'crates', 'rune-spell', 'assets');
        const spSrc = join(ws.dir, 'crates', 'rune-spell', 'src');
        const mathDir = join(ws.dir, 'crates', 'rune-kit-core', 'assets', 'math');
        for (const d of [hlDir, hlSrc, mmDir, mmSrc, spDir, spSrc, mathDir]) mkdirSync(d, { recursive: true });
        writeFileSync(join(hlDir, 'highlights.wasm'), '\0asm\x01\0\0\0hl-v1');
        writeFileSync(join(hlSrc, 'wasm_host.rs'), '');
        writeFileSync(join(mmDir, 'mermaid.wasm'), '\0asm\x01\0\0\0mm-v1');
        writeFileSync(join(mmSrc, 'wasm_host.rs'), '');
        writeFileSync(join(spDir, 'spell.wasm'), '\0asm\x01\0\0\0sp-v1');
        writeFileSync(join(spSrc, 'wasm_host.rs'), '');
        writeFileSync(join(mathDir, 'ratex-math.wasm.deflate'), 'math-wasm-v1');
        writeFileSync(join(mathDir, 'katex-fonts.pack.deflate'), 'math-fonts-v1');

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const depLine = [
            toPosix(join(hlSrc, 'wasm_host.rs')),
            toPosix(join(mmSrc, 'wasm_host.rs')),
            toPosix(join(spSrc, 'wasm_host.rs')),
            toPosix(join(mathDir, 'ratex-math.wasm.deflate')),
        ].join(' ');
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `printf 'demo.wasm: %s\\n' '${depLine}' > "$artifact_dir/demo.d"`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const assetsDoc = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.equal(assetsDoc.schema, 'rune-web-assets-v1');
        assert.match(assetsDoc.side_assets['highlights.wasm'], /^highlights\.[0-9a-f]{12}\.wasm$/);
        assert.match(assetsDoc.side_assets['mermaid.wasm'], /^mermaid\.[0-9a-f]{12}\.wasm$/);
        assert.match(assetsDoc.side_assets['spell.wasm'], /^spell\.[0-9a-f]{12}\.wasm$/);
        assert.match(assetsDoc.side_assets['math/ratex-math.wasm.deflate'], /^math\/ratex-math\.[0-9a-f]{12}\.wasm\.deflate$/);
        assert.match(assetsDoc.side_assets['math/katex-fonts.pack.deflate'], /^math\/katex-fonts\.[0-9a-f]{12}\.pack\.deflate$/);
        for (const hashedRel of Object.values(assetsDoc.side_assets)) {
            assert.ok(existsSync(join(ws.out, hashedRel)), `hashed side asset missing: ${hashedRel}`);
            assert.ok(assetsDoc.files.some((f) => f.path === hashedRel && /^[0-9a-f]{64}$/.test(f.sha256)));
        }

        for (const jsFile of ['app.js', 'app-webgl.js']) {
            const jsSrc = readFileSync(join(ws.out, jsFile), 'utf8');
            assert.ok(
                jsSrc.startsWith('globalThis.__runeAssetUrls = Object.assign(Object.create(null), {'),
                `${jsFile} must start with plain-object globalThis.__runeAssetUrls assignment`,
            );
            assert.equal(jsSrc.includes('import.meta.url'), false, `${jsFile} must NOT use new URL(..., import.meta.url)`);
            assert.ok(jsSrc.includes(assetsDoc.side_assets['mermaid.wasm']));
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('assets.json classifies split chunks named spell/mermaid/highlights as chunk rather than side_module (#8010)', () => {
    const ws = makeStubWorkspace();
    try {
        const fakeRune = join(ws.dir, 'bin', 'rune');
        writeFileSync(
            fakeRune,
            `#!/usr/bin/env bash
set -euo pipefail
shift
finalize_dir=
out_dir=
while (($#)); do
    case "$1" in
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir|-o) out_dir=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $finalize_dir ]]; then exit 0; fi
mkdir -p "$out_dir"
python3 - "$out_dir" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
wasm = b"\\x00asm\\x01\\x00\\x00\\x00"
(out / "main.wasm").write_bytes(wasm)
(out / "mermaid.1234567890ab.wasm").write_bytes(wasm)
(out / "spell.abcdef123456.wasm").write_bytes(wasm)
(out / "highlights.fedcba654321.wasm").write_bytes(wasm)
man = {
    "build_id": "0123456789abcdef",
    "main": {"file": "main.wasm", "hash": "0"*64, "raw_bytes": len(wasm), "brotli_bytes": None},
    "shared": None,
    "chunks": [
        {"name": "highlights", "file": "highlights.fedcba654321.wasm", "hash": "1"*64, "raw_bytes": len(wasm), "brotli_bytes": None, "imports": ["main"], "split_points": []},
        {"name": "mermaid", "file": "mermaid.1234567890ab.wasm", "hash": "2"*64, "raw_bytes": len(wasm), "brotli_bytes": None, "imports": ["main"], "split_points": []},
        {"name": "spell", "file": "spell.abcdef123456.wasm", "hash": "3"*64, "raw_bytes": len(wasm), "brotli_bytes": None, "imports": ["main"], "split_points": []},
    ],
}
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`,
        );
        chmodSync(fakeRune, 0o755);
        const env = { ...ws.env, RUNE_CLI: toPosix(fakeRune) };

        execFileSync('bash', [SCRIPT, 'demo', '--split', '--no-html', '--out', ws.out], { cwd: ws.dir, env });
        const assetsDoc = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.equal(assetsDoc.schema, 'rune-web-assets-v1');
        assert.deepEqual(assetsDoc.side_assets, {}, 'split chunks named highlights/mermaid/spell must not populate side_assets');
        for (const chunkFile of ['highlights.fedcba654321.wasm', 'mermaid.1234567890ab.wasm', 'spell.abcdef123456.wasm']) {
            const entry = assetsDoc.files.find((f) => f.path === chunkFile);
            assert.ok(entry, `missing assets.json entry for ${chunkFile}`);
            assert.equal(entry.kind, 'chunk', `${chunkFile} must be classified as kind="chunk"`);
            assert.equal('logical' in entry, false, `${chunkFile} must not carry a side-module logical mapping`);
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

function writeI18nFixture(i18nDir, locales) {
    mkdirSync(i18nDir, { recursive: true });
    const entries = locales.map(({ id, tag = id, embedded, txt, spans }) => {
        const txtBuf = Buffer.from(txt);
        const spansBuf = Buffer.from(spans);
        const txtHash = createHash('sha256').update(txtBuf).digest('hex').slice(0, 16);
        const spansHash = createHash('sha256').update(spansBuf).digest('hex').slice(0, 16);
        writeFileSync(join(i18nDir, `${id}.txt`), txtBuf);
        writeFileSync(join(i18nDir, `${id}.spans`), spansBuf);
        return {
            id,
            tag,
            embedded,
            txt: {
                file: `${id}.txt`,
                asset: `i18n/${id}.${txtHash}.txt`,
                sha256_16: txtHash,
            },
            spans: {
                file: `${id}.spans`,
                asset: `i18n/${id}.${spansHash}.spans`,
                sha256_16: spansHash,
            },
        };
    });
    const manifest = { version: 1, later: entries.some((e) => !e.embedded), locales: entries };
    writeFileSync(join(i18nDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
    return manifest;
}

test('copy_i18n_blobs stages deferred locale blobs, tracks manifest, prunes stale hashes, and preserves untracked i18n files (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        // Include a space in the OUT_DIR path to verify Make-escaped space + Windows backslash handling.
        const outDir = join(ws.dir, 'target', 'build', 'demo out', 'out');
        const i18nDir = join(outDir, 'i18n');
        const manV1 = writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello world', spans: Buffer.from([0, 0, 0, 0, 11, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'مرحبا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
            { id: 'fr', embedded: false, txt: 'Bonjour', spans: Buffer.from([0, 0, 0, 0, 7, 0, 0, 0]) },
        ]);

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const escapedEnTxt = join(i18nDir, 'en.txt').replace(/ /g, '\\ ');
        const escapedRs = join(outDir, 'i18n.rs').replace(/ /g, '\\ ');
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `printf 'demo.wasm: %s %s\\r\\n' '${escapedEnTxt}' '${escapedRs}' > "$artifact_dir/demo.d"`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        // Pre-existing untracked user file inside out/i18n/.
        mkdirSync(join(ws.out, 'i18n'), { recursive: true });
        writeFileSync(join(ws.out, 'i18n', 'custom.json'), '{"keep":true}\n');

        // Build 1: stages ar and fr hashed blobs, skips embedded en, updates manifest and assets.json.
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const arV1 = manV1.locales[1];
        const frV1 = manV1.locales[2];
        const enV1 = manV1.locales[0];

        assert.equal(existsSync(join(ws.out, enV1.txt.asset)), false, 'embedded locale txt must not be staged');
        assert.equal(existsSync(join(ws.out, enV1.spans.asset)), false, 'embedded locale spans must not be staged');
        assert.equal(readFileSync(join(ws.out, arV1.txt.asset), 'utf8'), 'مرحبا');
        assert.deepEqual(readFileSync(join(ws.out, arV1.spans.asset)), Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]));
        assert.equal(readFileSync(join(ws.out, frV1.txt.asset), 'utf8'), 'Bonjour');
        assert.deepEqual(readFileSync(join(ws.out, frV1.spans.asset)), Buffer.from([0, 0, 0, 0, 7, 0, 0, 0]));
        assert.equal(readFileSync(join(ws.out, 'i18n', 'custom.json'), 'utf8'), '{"keep":true}\n');

        const manifestV1 = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(
            manifestV1,
            ['app.js', 'app_bg.wasm', 'assets.json', arV1.txt.asset, arV1.spans.asset, frV1.txt.asset, frV1.spans.asset].sort(),
        );

        const assetsDocV1 = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        for (const rel of [arV1.txt.asset, arV1.spans.asset, frV1.txt.asset, frV1.spans.asset]) {
            const entry = assetsDocV1.files.find((f) => f.path === rel);
            assert.ok(entry, `assets.json missing staged i18n blob ${rel}`);
            assert.equal(entry.kind, 'i18n');
            assert.match(entry.sha256, /^[0-9a-f]{64}$/);
        }

        // Build 2: update ar.txt -> new ar hash staged, old ar hash pruned, custom.json preserved.
        const manV2 = writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello world', spans: Buffer.from([0, 0, 0, 0, 11, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'أهلا وسهلا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
            { id: 'fr', embedded: false, txt: 'Bonjour', spans: Buffer.from([0, 0, 0, 0, 7, 0, 0, 0]) },
        ]);
        const arV2 = manV2.locales[1];
        assert.notEqual(arV2.txt.asset, arV1.txt.asset);

        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(existsSync(join(ws.out, arV1.txt.asset)), false, 'stale ar.txt hash must be pruned');
        assert.equal(readFileSync(join(ws.out, arV2.txt.asset), 'utf8'), 'أهلا وسهلا');
        assert.equal(readFileSync(join(ws.out, frV1.txt.asset), 'utf8'), 'Bonjour');
        assert.equal(readFileSync(join(ws.out, 'i18n', 'custom.json'), 'utf8'), '{"keep":true}\n');

        const manifestV2 = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(
            manifestV2,
            ['app.js', 'app_bg.wasm', 'assets.json', arV2.txt.asset, arV2.spans.asset, frV1.txt.asset, frV1.spans.asset].sort(),
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('copy_i18n_blobs is a no-op creating no out/i18n directory when dep-info has no rune-i18n manifest (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(existsSync(join(ws.out, 'i18n')), false, 'out/i18n must not be created when no i18n manifest exists');
        const manifest = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifest, ['app.js', 'app_bg.wasm', 'assets.json']);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('copy_i18n_blobs fails closed on tampered manifest.json (path traversal, symlink, or SHA-256 mismatch) (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        const outDir = join(ws.dir, 'target', 'build', 'demo-123', 'out');
        const i18nDir = join(outDir, 'i18n');
        mkdirSync(i18nDir, { recursive: true });
        writeFileSync(join(ws.dir, 'escape.txt'), 'secret');
        mkdirSync(ws.out, { recursive: true });
        writeFileSync(join(ws.out, 'app.js'), '// previous build\n');

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const depRef = toPosix(join(i18nDir, 'en.txt'));
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `printf 'demo.wasm: %s\\n' '${depRef}' > "$artifact_dir/demo.d"`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        // Case 1: path traversal in file / asset (`../escape.txt`).
        const escHash = createHash('sha256').update('secret').digest('hex').slice(0, 16);
        writeFileSync(join(i18nDir, 'en.txt'), 'Hello');
        writeFileSync(
            join(i18nDir, 'manifest.json'),
            JSON.stringify({
                version: 1,
                later: true,
                locales: [
                    {
                        id: 'ar',
                        tag: 'ar',
                        embedded: false,
                        txt: { file: '../escape.txt', asset: `i18n/ar.${escHash}.txt`, sha256_16: escHash },
                        spans: { file: 'ar.spans', asset: `i18n/ar.${escHash}.spans`, sha256_16: escHash },
                    },
                ],
            }),
        );
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /unsafe i18n source filename/,
        );
        assert.equal(existsSync(join(ws.out, 'i18n')), false);
        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), '// previous build\n');

        // Case 2: mismatched SHA-256 digest.
        writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'مرحبا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
        ]);
        writeFileSync(join(i18nDir, 'ar.txt'), 'tampered-bytes');
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /i18n blob digest mismatch/,
        );
        assert.equal(existsSync(join(ws.out, 'i18n')), false);

        // Case 3: path traversal in asset field (`i18n/../escape.txt`).
        const manAssetEscape = writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'مرحبا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
        ]);
        manAssetEscape.locales[1].txt.asset = 'i18n/../escape.txt';
        writeFileSync(join(i18nDir, 'manifest.json'), JSON.stringify(manAssetEscape, null, 2) + '\n');
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /unsafe i18n asset path/,
        );
        assert.equal(existsSync(join(ws.out, 'i18n')), false);

        // Case 4: symlinked blob file.
        const manSym = writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'secret', spans: Buffer.from([0, 0, 0, 0, 6, 0, 0, 0]) },
        ]);
        assert.equal(manSym.locales[1].txt.sha256_16, escHash);
        rmSync(join(i18nDir, 'ar.txt'));
        symlinkSync(join(ws.dir, 'escape.txt'), join(i18nDir, 'ar.txt'));
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /refusing symlink in i18n blob/,
        );
        assert.equal(existsSync(join(ws.out, 'i18n')), false);
        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), '// previous build\n');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('copy_i18n_blobs stages and deduplicates blobs from both WebGPU and WebGL2 builds in --split --dual-gpu (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        const gpuOutDir = join(ws.dir, 'target', 'wasm32-unknown-unknown', 'release', 'build', 'demo-webgpu', 'out');
        const glOutDir = join(ws.dir, 'target', 'wasm32-unknown-unknown', 'release', 'build', 'demo-webgl', 'out');
        const manGpu = writeI18nFixture(join(gpuOutDir, 'i18n'), [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'مرحبا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
            { id: 'fr', embedded: false, txt: 'Bonjour', spans: Buffer.from([0, 0, 0, 0, 7, 0, 0, 0]) },
        ]);
        const manGl = writeI18nFixture(join(glOutDir, 'i18n'), [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'fr', embedded: false, txt: 'Bonjour', spans: Buffer.from([0, 0, 0, 0, 7, 0, 0, 0]) },
            { id: 'ja', embedded: false, txt: 'こんにちは', spans: Buffer.from([0, 0, 0, 0, 15, 0, 0, 0]) },
        ]);

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const gpuDep = toPosix(join(gpuOutDir, 'i18n', 'en.txt'));
        const glDep = toPosix(join(glOutDir, 'i18n', 'en.txt'));
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `if [[ "$*" == *webgl* ]]; then printf 'demo.wasm: %s\\n' '${glDep}' > "$artifact_dir/demo.d"; else printf 'demo.wasm: %s\\n' '${gpuDep}' > "$artifact_dir/demo.d"; fi`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        const fakeRune = join(ws.dir, 'bin', 'rune');
        writeFileSync(
            fakeRune,
            `#!/usr/bin/env bash
set -euo pipefail
shift # split
finalize_dir=
out_dir=
chunk_tag=
while (($#)); do
    case "$1" in
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir|-o) out_dir=$2; shift 2 ;;
        --chunk-tag) chunk_tag=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $finalize_dir ]]; then
    exit 0
fi
mkdir -p "$out_dir"
python3 - "$out_dir" "$chunk_tag" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
tag = sys.argv[2] or None
wasm = b"\\x00asm\\x01\\x00\\x00\\x00"
(out / "main.wasm").write_bytes(wasm)
cf = f"settings.{tag}.000000000002.wasm" if tag else "settings.000000000002.wasm"
(out / cf).write_bytes(wasm)
man = {
    "build_id": "0000000000000001",
    "main": {"file": "main.wasm", "hash": "0"*64, "raw_bytes": len(wasm), "brotli_bytes": None},
    "shared": None,
    "chunks": [{"name": "settings", "file": cf, "hash": "2"*64, "raw_bytes": len(wasm), "brotli_bytes": None, "imports": ["main"], "split_points": []}],
}
if tag:
    man["chunk_tag"] = tag
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`,
        );
        chmodSync(fakeRune, 0o755);

        const env = { ...ws.env, RUNE_CLI: toPosix(fakeRune) };
        execFileSync('bash', [SCRIPT, 'demo', '--split', '--dual-gpu', '--no-html', '--out', ws.out], { cwd: ws.dir, env });

        const expected = [
            manGpu.locales[1].txt.asset,
            manGpu.locales[1].spans.asset,
            manGpu.locales[2].txt.asset,
            manGpu.locales[2].spans.asset,
            manGl.locales[2].txt.asset,
            manGl.locales[2].spans.asset,
        ];
        for (const rel of expected) {
            assert.ok(existsSync(join(ws.out, rel)), `expected staged dual-gpu i18n blob: ${rel}`);
        }
        assert.equal(existsSync(join(ws.out, manGpu.locales[0].txt.asset)), false, 'embedded en must not be staged');

        const buildManifest = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        for (const rel of expected) {
            assert.ok(buildManifest.includes(rel), `.rune-web-build-manifest missing ${rel}`);
        }
        const assetsDoc = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        for (const rel of expected) {
            const entry = assetsDoc.files.find((f) => f.path === rel);
            assert.ok(entry && entry.kind === 'i18n', `assets.json missing i18n entry for ${rel}`);
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('publish_staged_output rejects symlinked out/i18n and untracked colliding i18n files without mutating $out (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        const outDir = join(ws.dir, 'target', 'build', 'demo-guard', 'out');
        const i18nDir = join(outDir, 'i18n');
        const man = writeI18nFixture(i18nDir, [
            { id: 'en', embedded: true, txt: 'Hello', spans: Buffer.from([0, 0, 0, 0, 5, 0, 0, 0]) },
            { id: 'ar', embedded: false, txt: 'مرحبا', spans: Buffer.from([0, 0, 0, 0, 10, 0, 0, 0]) },
        ]);
        const arTxtRel = man.locales[1].txt.asset;

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const depRef = toPosix(join(i18nDir, 'en.txt'));
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `printf 'demo.wasm: %s\\n' '${depRef}' > "$artifact_dir/demo.d"`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        // Case 1: $out/i18n is a symlink to an outside directory.
        const outsideDir = join(ws.dir, 'outside-i18n');
        mkdirSync(outsideDir, { recursive: true });
        mkdirSync(ws.out, { recursive: true });
        writeFileSync(join(ws.out, 'app.js'), '// keep-original\n');
        symlinkSync(outsideDir, join(ws.out, 'i18n'), 'dir');

        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /refusing symlinked i18n output directory/,
        );
        assert.deepEqual(readdirSync(outsideDir), [], 'symlink target directory must remain untouched');
        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), '// keep-original\n');

        // Case 2: $out/i18n/<name> already exists as an untracked user file (not in .rune-web-build-manifest).
        rmSync(join(ws.out, 'i18n'));
        mkdirSync(join(ws.out, 'i18n'), { recursive: true });
        writeFileSync(join(ws.out, arTxtRel), 'user-owned-content\n');

        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env, stdio: 'pipe' }),
            /refusing to overwrite untracked existing file/,
        );
        assert.equal(readFileSync(join(ws.out, arTxtRel), 'utf8'), 'user-owned-content\n');
        assert.equal(readFileSync(join(ws.out, 'app.js'), 'utf8'), '// keep-original\n');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('copy_i18n_blobs ignores application src/i18n.rs and src/i18n/manifest.json outside Cargo OUT_DIR (#8013)', () => {
    const ws = makeStubWorkspace();
    try {
        const srcDir = join(ws.dir, 'src');
        const srcI18nDir = join(srcDir, 'i18n');
        mkdirSync(srcI18nDir, { recursive: true });
        writeFileSync(join(srcDir, 'i18n.rs'), '// user application module\n');
        // Deliberately non-Rune manifest.json that would fail validation if misidentified as generated OUT_DIR output.
        writeFileSync(join(srcI18nDir, 'manifest.json'), '{"appCustom": true}\n');
        writeFileSync(join(srcI18nDir, 'en.txt'), 'not-generated\n');

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const depRefs = [
            toPosix(join(srcDir, 'i18n.rs')),
            toPosix(join(srcI18nDir, 'manifest.json')),
            toPosix(join(srcI18nDir, 'en.txt')),
        ].join(' ');
        writeFileSync(
            cargoPath,
            origCargo.replace(
                ': > "$artifact_dir/demo.d"',
                `printf 'demo.wasm: %s\\n' '${depRefs}' > "$artifact_dir/demo.d"`,
            ),
        );
        chmodSync(cargoPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(existsSync(join(ws.out, 'i18n')), false, 'user src/i18n must never be treated as generated Cargo OUT_DIR');
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

function encodeUleb128(value) {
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

function makeWasmWithTargetFeatures(entries) {
    const name = Buffer.from('target_features', 'utf8');
    const body = [...encodeUleb128(name.length), ...name, ...encodeUleb128(entries.length)];
    for (const [prefix, feature] of entries) {
        const featBytes = Buffer.from(feature, 'utf8');
        body.push(prefix.charCodeAt(0), ...encodeUleb128(featBytes.length), ...featBytes);
    }
    return Buffer.from([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        0x00, ...encodeUleb128(body.length), ...body,
    ]);
}

const EXPECTED_DEFAULT_WASM_FEATURES = [
    'mutable-globals',
    'sign-ext',
    'nontrapping-float-to-int',
    'multivalue',
    'bulk-memory',
    'reference-types',
];

test('emits default wasm_features in assets.json and stamps BUILD_WASM_FEATURES in --dual-gpu loader.js (#8629)', () => {
    const ws = makeStubWorkspace();
    try {
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        const singleAssets = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.deepEqual(singleAssets.wasm_features, EXPECTED_DEFAULT_WASM_FEATURES);

        const dualOut = join(ws.dir, 'out-dual');
        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--no-html', '--out', dualOut], { cwd: ws.dir, env: ws.env });
        const dualAssets = JSON.parse(readFileSync(join(dualOut, 'assets.json'), 'utf8'));
        assert.deepEqual(dualAssets.wasm_features, EXPECTED_DEFAULT_WASM_FEATURES);

        const loaderJs = readFileSync(join(dualOut, 'loader.js'), 'utf8');
        assert.ok(loaderJs.startsWith('// Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`.\n'));
        assert.equal(loaderJs.includes('const BUILD_WASM_FEATURES = null;'), false);
        assert.ok(
            loaderJs.includes(`const BUILD_WASM_FEATURES = ${JSON.stringify(EXPECTED_DEFAULT_WASM_FEATURES)};`),
            'loader.js must stamp canonical default BUILD_WASM_FEATURES',
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('scans pre-bindgen target_features custom section (+simd128, +wide-arithmetic, =atomics) and ignores unknown/disallowed flags (#8629)', async () => {
    const ws = makeStubWorkspace();
    try {
        const primaryWasm = join(ws.dir, 'primary.wasm');
        const webglWasm = join(ws.dir, 'webgl.wasm');
        writeFileSync(primaryWasm, makeWasmWithTargetFeatures([
            ['+', 'simd128'],
            ['+', 'wide-arithmetic'],
            ['+', 'call-indirect-overlong'],
            ['-', 'tail-call'],
        ]));
        writeFileSync(webglWasm, makeWasmWithTargetFeatures([
            ['=', 'atomics'],
        ]));

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const targetLine = "printf '\\0asm\\1\\0\\0\\0' > \"$artifact_dir/demo.wasm\"";
        assert.ok(origCargo.includes(targetLine), 'stub cargo must contain expected demo.wasm write line');
        const copySnippet = `if [[ "$*" == *"rune/webgl"* ]]; then cp "${toPosix(webglWasm)}" "$artifact_dir/demo.wasm"; else cp "${toPosix(primaryWasm)}" "$artifact_dir/demo.wasm"; fi`;
        writeFileSync(cargoPath, origCargo.replace(targetLine, copySnippet));
        chmodSync(cargoPath, 0o755);

        // Stub wasm-bindgen overwrites output with bare 8-byte wasm (no target_features),
        // confirming web-build.sh scans the pre-bindgen cargo artifact.
        execFileSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--no-html', '--out', ws.out], { cwd: ws.dir, env: ws.env });

        const expected = [...EXPECTED_DEFAULT_WASM_FEATURES, 'simd128', 'threads', 'wide-arithmetic'];
        const assetsDoc = JSON.parse(readFileSync(join(ws.out, 'assets.json'), 'utf8'));
        assert.deepEqual(assetsDoc.wasm_features, expected);

        const loaderJs = readFileSync(join(ws.out, 'loader.js'), 'utf8');
        assert.ok(
            loaderJs.includes(`const BUILD_WASM_FEATURES = ${JSON.stringify(expected)};`),
            'loader.js must embed merged target_features without unknown flags',
        );

        const builtLoader = await import(`${pathToFileURL(join(ws.out, 'loader.js')).href}?t=feat-${Date.now()}`);
        const simdMissing = await builtLoader.checkWasmSupport({
            webAssembly: {
                validate: (bytes) => bytes !== builtLoader.WASM_FEATURE_PROBES.simd128,
                compile: async () => ({}),
                instantiate: async () => ({}),
            },
        });
        assert.equal(simdMissing.supported, false);
        assert.equal(simdMissing.reason, 'missing-features');
        assert.deepEqual([...simdMissing.unsupported], ['simd128']);

        const wideMissing = await builtLoader.checkWasmSupport({
            webAssembly: {
                validate: (bytes) => bytes !== builtLoader.WASM_FEATURE_PROBES['wide-arithmetic'],
                compile: async () => ({}),
                instantiate: async () => ({}),
            },
        });
        assert.equal(wideMissing.supported, false);
        assert.equal(wideMissing.reason, 'missing-features');
        assert.deepEqual([...wideMissing.unsupported], ['wide-arithmetic']);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--size runs per-file esbuild minification on entry and snippets before content-addressing and skips with a note when absent', () => {
    const ws = makeStubWorkspace();
    try {
        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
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
mkdir -p "$out_dir/snippets/rune-web-1234567890abcdef"
printf '// snippet comment\\nexport function helper(  ) { return 7; }\\n' > "$out_dir/snippets/rune-web-1234567890abcdef/bridge.js"
printf "// entry comment\\nimport { helper } from './snippets/rune-web-1234567890abcdef/bridge.js';\\nexport default async function init() { return helper(); }\\n" > "$out_dir/\${out_name}.js"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        // 1. Default build (without --size) does not invoke esbuild even if installed.
        const esbuildLog = join(ws.dir, 'esbuild-calls.log');
        const esbuildPath = join(ws.dir, 'bin', 'esbuild');
        writeFileSync(
            esbuildPath,
            `#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "${toPosix(esbuildLog)}"
in_file=
out_file=
loader_no_ext=false
while (($#)); do
    case "$1" in
        --outfile=*) out_file="\${1#--outfile=}"; shift ;;
        --bundle) echo "unexpected --bundle flag" >&2; exit 9 ;;
        --loader=*) loader_no_ext=true; shift ;;
        -*) shift ;;
        *) in_file=$1; shift ;;
    esac
done
if $loader_no_ext && [[ -n $in_file ]]; then
    echo 'X [ERROR] "loader" without extension only applies when reading from stdin' >&2
    exit 1
fi
sed -e '/^\\/\\//d' -e 's/  */ /g' "$in_file" > "$out_file"
`,
        );
        chmodSync(esbuildPath, 0o755);

        const defaultOut = join(ws.dir, 'out-default');
        execFileSync('bash', [SCRIPT, 'demo', '--no-html', '--out', defaultOut], {
            cwd: ws.dir,
            env: ws.env,
            stdio: 'pipe',
        });
        assert.equal(existsSync(esbuildLog), false, 'default build must not invoke esbuild');

        // 2. --size with esbuild on PATH minifies entry and snippet per file before content-addressing.
        const minOut = join(ws.dir, 'out-min');
        execFileSync('bash', [SCRIPT, 'demo', '--size', '--no-html', '--out', minOut], {
            cwd: ws.dir,
            env: ws.env,
            stdio: 'pipe',
        });
        const calls = readFileSync(esbuildLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(calls.length, 2, `expected 2 per-file esbuild calls, got: ${calls.join(' | ')}`);
        for (const call of calls) {
            assert.match(call, /--minify\b/);
            assert.ok(!call.includes('--bundle'), `esbuild must run per-file without --bundle: ${call}`);
            assert.ok(!/(?:^|\s)--loader=/.test(call), `esbuild must not pass --loader=<name> for file inputs: ${call}`);
            assert.match(call, /(?:^|\s)--outfile=.*[/\\]\.rune-min-[A-Za-z0-9_-]{6}$/, `esbuild must write to a unique temp file: ${call}`);
        }
        const defaultSnipDirs = readdirSync(join(defaultOut, 'snippets'));
        const minSnipDirs = readdirSync(join(minOut, 'snippets'));
        assert.equal(minSnipDirs.length, 1);
        assert.notEqual(
            minSnipDirs[0],
            defaultSnipDirs[0],
            'snippet content-address hash must reflect minified snippet bytes',
        );
        const minApp = readFileSync(join(minOut, 'app.js'), 'utf8');
        assert.ok(!minApp.includes('// entry comment'), minApp);
        assert.ok(minApp.includes(`./snippets/${minSnipDirs[0]}/bridge.js`), minApp);
        const minSnip = readFileSync(join(minOut, 'snippets', minSnipDirs[0], 'bridge.js'), 'utf8');
        assert.ok(!minSnip.includes('// snippet comment'), minSnip);
        assert.deepEqual(
            readdirSync(join(minOut, 'snippets', minSnipDirs[0])),
            ['bridge.js'],
            'temporary minification files must not remain in snippet output',
        );
        assert.ok(
            !readdirSync(minOut).some((name) => name.startsWith('.rune-min-') || name.endsWith('.min.js')),
            'temporary minification files must not remain in output root',
        );

        // 3. --size without esbuild on PATH skips JS minification with a clear note and succeeds.
        rmSync(esbuildPath);
        const pathEntries = (process.env.PATH ?? '').split(delimiter).filter(Boolean);
        const filteredEntries = pathEntries.filter(
            (dir) => !existsSync(join(dir, 'esbuild')) || existsSync(join(dir, 'python3')),
        );
        const hasSharedSystemEsbuild = filteredEntries.some((dir) => existsSync(join(dir, 'esbuild')));
        if (!hasSharedSystemEsbuild) {
            const noEsbuildOut = join(ws.dir, 'out-no-esbuild');
            const res = spawnSync('bash', [SCRIPT, 'demo', '--size', '--no-html', '--out', noEsbuildOut], {
                cwd: ws.dir,
                env: { ...ws.env, PATH: [join(ws.dir, 'bin'), ...filteredEntries].join(delimiter) },
                encoding: 'utf8',
            });
            assert.equal(res.status, 0, res.stderr);
            assert.match(res.stderr, /note: esbuild not found; skipping JS minification/);
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--build-std is documented, validates release/nightly/rust-src, and scopes nightly flags to wasm32 cargo build', () => {
    const help = execFileSync('bash', [SCRIPT, '--help'], { encoding: 'utf8' });
    assert.match(help, /--build-std\b/);

    const ws = makeStubWorkspace();
    try {
        // 1. Rejects --build-std combined with --dev.
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--build-std', '--dev', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
                stdio: 'pipe',
            }),
            /--build-std is release-only and cannot be combined with --dev/,
        );

        // 2. Rejects non-nightly rustc.
        const rustcPath = join(ws.dir, 'bin', 'rustc');
        const fakeSysroot = join(ws.dir, 'sysroot');
        writeFileSync(
            rustcPath,
            `#!/usr/bin/env bash
if [[ "\${1:-}" == "-vV" ]]; then
    echo "rustc 1.90.0"
    echo "release: 1.90.0"
    exit 0
fi
if [[ "\${1:-}" == "--print" && "\${2:-}" == "sysroot" ]]; then
    echo "${toPosix(fakeSysroot)}"
    exit 0
fi
exit 1
`,
        );
        chmodSync(rustcPath, 0o755);
        const envWithRustc = { ...ws.env, RUSTC: rustcPath };
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--build-std', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: envWithRustc,
                stdio: 'pipe',
            }),
            /--build-std requires a nightly rustc \(active: 1\.90\.0\)/,
        );

        // 3. Rejects nightly rustc without rust-src.
        writeFileSync(
            rustcPath,
            `#!/usr/bin/env bash
if [[ "\${1:-}" == "-vV" ]]; then
    echo "rustc 1.92.0-nightly (000000000 2026-12-01)"
    echo "release: 1.92.0-nightly"
    exit 0
fi
if [[ "\${1:-}" == "--print" && "\${2:-}" == "sysroot" ]]; then
    echo "${toPosix(fakeSysroot)}"
    exit 0
fi
exit 1
`,
        );
        chmodSync(rustcPath, 0o755);
        assert.throws(
            () => execFileSync('bash', [SCRIPT, 'demo', '--build-std', '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: envWithRustc,
                stdio: 'pipe',
            }),
            /--build-std requires the rust-src component/,
        );

        // 4. Succeeds with nightly + rust-src and passes flags only to wasm32 cargo build (not metadata).
        mkdirSync(join(fakeSysroot, 'lib', 'rustlib', 'src', 'rust', 'library', 'std'), { recursive: true });
        writeFileSync(join(fakeSysroot, 'lib', 'rustlib', 'src', 'rust', 'library', 'std', 'Cargo.toml'), '[package]\nname = "std"\n');
        const metaEnvLog = join(ws.dir, 'meta-rustflags');
        const buildEnvLog = join(ws.dir, 'build-rustflags');
        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const patchedCargo = origCargo
            .replace(
                'if [[ "${1:-}" == "metadata" ]]; then',
                `if [[ "\${1:-}" == "metadata" ]]; then\n    printf 'RUSTFLAGS=%s\\nCARGO_ENCODED_RUSTFLAGS=%s\\n' "\${RUSTFLAGS:-}" "\${CARGO_ENCODED_RUSTFLAGS:-}" > "${toPosix(metaEnvLog)}"`,
            )
            .replace(
                'if [[ "${1:-}" == "build" ]]; then',
                `if [[ "\${1:-}" == "build" ]]; then\n    printf '%s' "\${CARGO_ENCODED_RUSTFLAGS:-}" > "${toPosix(buildEnvLog)}"`,
            );
        assert.notEqual(patchedCargo, origCargo, 'expected stub cargo to contain metadata/build hooks');
        writeFileSync(cargoPath, patchedCargo);
        chmodSync(cargoPath, 0o755);

        const buildStdEnv = { ...envWithRustc, RUSTFLAGS: '' };
        delete buildStdEnv.CARGO_ENCODED_RUSTFLAGS;
        execFileSync('bash', [SCRIPT, 'demo', '--build-std', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: buildStdEnv,
            stdio: 'pipe',
        });
        const cargoArgs = readFileSync(join(ws.dir, 'cargo-args'), 'utf8').split(/\r?\n/);
        assert.ok(cargoArgs.includes('-Z'), cargoArgs.join(' '));
        assert.ok(cargoArgs.includes('build-std=std,panic_abort'), cargoArgs.join(' '));
        assert.ok(cargoArgs.includes('build-std-features=optimize_for_size'), cargoArgs.join(' '));
        const buildFlags = readFileSync(buildEnvLog, 'utf8').split('\x1f');
        const hasBuildFlagPair = (a, b) => buildFlags.some((flag, i) => flag === a && buildFlags[i + 1] === b);
        assert.ok(hasBuildFlagPair('-Z', 'unstable-options'), JSON.stringify(buildFlags));
        assert.ok(hasBuildFlagPair('-C', 'panic=immediate-abort'), JSON.stringify(buildFlags));
        assert.ok(hasBuildFlagPair('-Z', 'location-detail=none'), JSON.stringify(buildFlags));
        const metaRf = readFileSync(metaEnvLog, 'utf8');
        assert.ok(!metaRf.includes('immediate-abort'), `cargo metadata must not inherit immediate-abort: ${metaRf}`);
        assert.ok(!metaRf.includes('location-detail=none'), `cargo metadata must not inherit location-detail: ${metaRf}`);
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('default --size/--split compares 1x wasm-opt -Oz by transfer size, supports --opt-by raw, gzip fallback, and --size-report stripping', async () => {
    const { measureBrotliSize, measureGzipSize, stripNameSection } = await import('./wasm-size-report.mjs');
    const ws = makeStubWorkspace();
    try {
        const encodeU32 = (n) => {
            const out = [];
            let v = n >>> 0;
            do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
            return out;
        };
        const encodeStr = (s) => {
            const b = [...new TextEncoder().encode(s)];
            return [...encodeU32(b.length), ...b];
        };
        const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
        const encodeNameSection = (entries) => {
            const sub = [...encodeU32(entries.length)];
            for (const [idx, nm] of entries) {
                sub.push(...encodeU32(idx), ...encodeStr(nm));
            }
            return encodeSec(0, [...encodeStr('name'), 1, ...encodeU32(sub.length), ...sub]);
        };
        const makeCodeAndData = (dataPayload) => new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
            ...encodeSec(10, [1, ...encodeU32(48), ...new Array(48).fill(0x01)]),
            ...encodeSec(11, dataPayload),
        ]);
        const withNames = (wasm, entries) => new Uint8Array([...wasm, ...encodeNameSection(entries)]);
        const highEntropy = (len, seed) => {
            const out = new Array(len);
            let s = seed >>> 0;
            for (let i = 0; i < len; i++) {
                s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
                out[i] = (s >>> 24) & 0xff;
            }
            return out;
        };

        const rawGood = makeCodeAndData(new Array(300).fill(0x41));
        const ozBad = makeCodeAndData(highEntropy(220, 22));
        const rawBad = makeCodeAndData(highEntropy(280, 55));
        const ozGood = makeCodeAndData(new Array(260).fill(0x42));
        const ozBiggerRaw = makeCodeAndData(new Array(340).fill(0x43));

        assert.ok(ozBad.length < rawGood.length, 'fixture: -Oz is smaller raw than rawGood');
        assert.ok(measureBrotliSize(ozBad) > measureBrotliSize(rawGood), 'fixture: -Oz grows brotli');
        assert.ok(measureGzipSize(ozBad) > measureGzipSize(rawGood), 'fixture: -Oz grows gzip');
        assert.ok(measureBrotliSize(ozGood) < measureBrotliSize(rawBad), 'fixture: ozGood beats rawBad in brotli');
        assert.ok(ozBiggerRaw.length > rawGood.length, 'fixture: ozBiggerRaw is larger raw than rawGood');

        const bulkyNames = Array.from({ length: 40 }, (_, i) => [
            i,
            i === 0
                ? '_ZN10kept_crate4draw17h0123456789abcdefE'
                : `rune::sym_${i}_${((i * 2654435761) >>> 0).toString(16)}_${((i * 1597334677) >>> 0).toString(36)}`,
        ]);
        const tinyOptNames = [[0, '_ZN9opt_crate4draw17h0123456789abcdefE']];
        const rawNamed = withNames(rawGood, bulkyNames);
        const ozNamed = withNames(ozBad, tinyOptNames);
        assert.ok(measureBrotliSize(rawNamed) > measureBrotliSize(ozNamed), 'fixture: unstripped name section skews brotli');
        assert.ok(
            measureBrotliSize(stripNameSection(rawNamed)) < measureBrotliSize(stripNameSection(ozNamed)),
            'fixture: stripped unoptimized wins brotli',
        );

        let tieSmall = null;
        let tieLarge = null;
        for (let n = 180; n <= 400; n++) {
            const a = makeCodeAndData(new Array(n).fill(0x41));
            const b = makeCodeAndData(new Array(n + 1).fill(0x41));
            if (measureBrotliSize(a) === measureBrotliSize(b)) {
                tieSmall = a;
                tieLarge = b;
                break;
            }
        }
        assert.ok(tieSmall && tieLarge, 'fixture: expected brotli-tie payload pair');
        const tieSmallNamed = withNames(tieSmall, bulkyNames);
        const tieLargeNamed = withNames(tieLarge, tinyOptNames);
        assert.ok(tieSmallNamed.length > tieLargeNamed.length, 'fixture: unstripped tieSmallNamed is larger than tieLargeNamed');
        assert.equal(measureBrotliSize(stripNameSection(tieSmallNamed)), measureBrotliSize(stripNameSection(tieLargeNamed)));
        assert.ok(stripNameSection(tieSmallNamed).length < stripNameSection(tieLargeNamed).length);

        const rawPath = join(ws.dir, 'raw.wasm');
        const ozPath = join(ws.dir, 'oz.wasm');
        const osPath = join(ws.dir, 'os.wasm');
        const o3Path = join(ws.dir, 'o3.wasm');
        const chunkOzPath = join(ws.dir, 'chunk-oz.wasm');
        const optLog = join(ws.dir, 'wasm-opt.log');

        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=; out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default async function init() {}\\n' > "$out_dir/\${out_name}.js"
cp "${toPosix(rawPath)}" "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        const wasmOptPath = join(ws.dir, 'bin', 'wasm-opt');
        writeFileSync(
            wasmOptPath,
            `#!/usr/bin/env bash
set -euo pipefail
level=""; out_file=""; in_file=""
while (($#)); do
    case "$1" in
        -Oz|-Os|-O3) level="$1"; shift ;;
        -o) out_file="$2"; shift 2 ;;
        -*) shift ;;
        *) in_file="$1"; shift ;;
    esac
done
base=$(basename "$in_file")
printf '%s %s\\n' "$base" "$level" >> "${toPosix(optLog)}"
if [[ "$base" == settings.* && -f "${toPosix(chunkOzPath)}" ]]; then
    cp "${toPosix(chunkOzPath)}" "$out_file"
    exit 0
fi
case "$level" in
    -Oz) cp "${toPosix(ozPath)}" "$out_file" ;;
    -Os) cp "${toPosix(osPath)}" "$out_file" ;;
    -O3) cp "${toPosix(o3Path)}" "$out_file" ;;
    *) echo "unexpected opt level: $level" >&2; exit 1 ;;
esac
`,
        );
        chmodSync(wasmOptPath, 0o755);

        const cleanEnv = { ...ws.env };
        for (const k of Object.keys(cleanEnv)) {
            if (k.startsWith('CARGO_PROFILE_RELEASE_') || k === 'RUSTFLAGS' || k === 'CARGO_ENCODED_RUSTFLAGS') delete cleanEnv[k];
        }

        const runBuild = (args, env = cleanEnv, bashBin = 'bash') => {
            writeFileSync(optLog, '');
            const res = spawnSync(bashBin, [SCRIPT, 'demo', ...args, '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env,
                encoding: 'utf8',
            });
            return {
                ...res,
                optCalls: readFileSync(optLog, 'utf8').trim() ? readFileSync(optLog, 'utf8').trim().split(/\r?\n/) : [],
            };
        };

        // 1) Default --size when -Oz shrinks raw but grows Brotli: 1x -Oz, keeps unoptimized, emits stderr note.
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, ozBad);
        let res = runBuild(['--size']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawGood);
        assert.match(
            res.stderr,
            new RegExp(
                `note: app_bg\\.wasm: keeping unoptimized wasm \\(wasm-opt -Oz grew brotli size from ${measureBrotliSize(rawGood)} to ${measureBrotliSize(ozBad)} bytes; pass --opt-by raw to prefer smaller raw bytes, or --opt-level z to force -Oz\\)`,
            ),
        );
        assert.equal(existsSync(join(ws.out, 'app_bg.wasm.opt.wasm')), false);

        // 2) Default --size when -Oz is byte-identical: keeps unoptimized silently.
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, rawGood);
        res = runBuild(['--size']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawGood);
        assert.doesNotMatch(res.stderr, /keeping unoptimized wasm/);

        // 3) Default --size when -Oz wins Brotli: keeps -Oz.
        writeFileSync(rawPath, rawBad);
        writeFileSync(ozPath, ozGood);
        res = runBuild(['--size']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), ozGood);
        assert.doesNotMatch(res.stderr, /keeping unoptimized wasm/);

        // 4) Default --size when -Oz ties Brotli bytes but grows raw bytes: keeps unoptimized with truthful note.
        writeFileSync(rawPath, tieSmall);
        writeFileSync(ozPath, tieLarge);
        res = runBuild(['--size']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), tieSmall);
        assert.match(
            res.stderr,
            new RegExp(
                `note: app_bg\\.wasm: keeping unoptimized wasm \\(wasm-opt -Oz kept brotli size at ${measureBrotliSize(tieSmall)} bytes but grew raw size from ${tieSmall.length} to ${tieLarge.length} bytes; pass --opt-level z to force -Oz\\)`,
            ),
        );

        // 5) --size --opt-by raw keeps -Oz when raw shrinks (even when Brotli grows).
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, ozBad);
        res = runBuild(['--size', '--opt-by', 'raw']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), ozBad);
        assert.match(res.stderr, new RegExp(`opt-by raw: app_bg\\.wasm -> -Oz \\(${ozBad.length} bytes raw\\)`));

        // 6) --size --opt-by raw keeps unoptimized when -Oz grows raw.
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, ozBiggerRaw);
        res = runBuild(['--size', '--opt-by=raw']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawGood);
        assert.match(res.stderr, new RegExp(`opt-by raw: app_bg\\.wasm -> none \\(${rawGood.length} bytes raw\\)`));

        // 7) --size --opt-level z forces -Oz unconditionally.
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, ozBad);
        res = runBuild(['--size', '--opt-level', 'z']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), ozBad);
        assert.doesNotMatch(res.stderr, /keeping unoptimized wasm/);

        // 8) --size --report-json compares stripped bytes, keeps stdout pure JSON, and attributes kept unoptimized wasm.
        writeFileSync(rawPath, rawNamed);
        writeFileSync(ozPath, ozNamed);
        res = runBuild(['--size', '--report-json']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
        assert.match(res.stderr, /note: app_bg\.wasm: keeping unoptimized wasm/);
        const report = JSON.parse(res.stdout);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawGood);
        assert.equal(report.sizes.raw, rawGood.length);
        assert.equal(report.has_name_section, true);
        assert.equal(report.crates[0].crate, 'kept_crate');
        assert.equal(existsSync(join(ws.out, '.wasm-size-report.named.wasm')), false);

        // 9) --opt-by brotli --report-json breaks Brotli tie using stripped raw size (not unstripped name section).
        writeFileSync(rawPath, tieSmallNamed);
        writeFileSync(ozPath, tieLargeNamed);
        writeFileSync(osPath, tieLargeNamed);
        writeFileSync(o3Path, tieLargeNamed);
        res = runBuild(['--opt-by', 'brotli', '--report-json']);
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz', 'app_bg.wasm -Os', 'app_bg.wasm -O3']);
        assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), tieSmall);
        assert.match(res.stderr, /opt-by brotli: app_bg\.wasm -> none/);
        assert.equal(JSON.parse(res.stdout).crates[0].crate, 'kept_crate');

        // 10) Default --split --report-json runs 1x -Oz per artifact, keeps unoptimized main, keeps winning chunk, stdout pure JSON.
        writeFileSync(rawPath, rawGood);
        writeFileSync(ozPath, ozBad);
        writeFileSync(chunkOzPath, ozGood);
        const fakeRune = join(ws.dir, 'bin', 'rune');
        writeFileSync(
            fakeRune,
            `#!/usr/bin/env bash
set -euo pipefail
shift
finalize_dir=; out_dir=
while (($#)); do
    case "$1" in
        --finalize-manifest) finalize_dir=$2; shift 2 ;;
        --out-dir|-o) out_dir=$2; shift 2 ;;
        *) shift ;;
    esac
done
if [[ -n $finalize_dir ]]; then
    python3 - "$finalize_dir" <<'PY'
import hashlib, json, os, pathlib, sys
stage = pathlib.Path(sys.argv[1])
mpath = stage / "split-manifest.json"
m = json.loads(mpath.read_text(encoding="utf-8"))
bid = "0123456789abcdef"
m["build_id"] = bid
main_p = stage / m["main"]["file"]
sec = b"\\x0drune_build_id" + bid.encode()
main_b = main_p.read_bytes() + b"\\x00" + bytes([len(sec)]) + sec
main_p.write_bytes(main_b)
m["main"]["raw_bytes"] = len(main_b)
for ent in m.get("chunks") or []:
    p = stage / ent["file"]
    b = p.read_bytes()
    d12 = hashlib.sha256((ent["name"] + "\\0").encode() + b).hexdigest()[:12]
    nf = f"{ent['name']}.{d12}.wasm"
    if nf != ent["file"]:
        os.replace(p, stage / nf)
        ent["file"] = nf
    ent["raw_bytes"] = len(b)
mpath.write_text(json.dumps(m, indent=2) + "\\n", encoding="utf-8")
PY
    exit 0
fi
mkdir -p "$out_dir"
python3 - "$out_dir" <<'PY'
import base64, json, pathlib, sys
out = pathlib.Path(sys.argv[1])
main_b = base64.b64decode("${Buffer.from(rawGood).toString('base64')}")
chunk_b = base64.b64decode("${Buffer.from(rawBad).toString('base64')}")
cf = "settings.000000000002.wasm"
(out / "main.wasm").write_bytes(main_b)
(out / cf).write_bytes(chunk_b)
man = {
    "build_id": "0000000000000001",
    "main": {"file": "main.wasm", "hash": "0"*64, "raw_bytes": len(main_b), "brotli_bytes": None},
    "shared": None,
    "chunks": [{"name": "settings", "file": cf, "hash": "2"*64, "raw_bytes": len(chunk_b), "brotli_bytes": None, "imports": ["main"], "split_points": ["__rune_split_impl_settings"]}],
}
(out / "split-manifest.json").write_text(json.dumps(man, indent=2) + "\\n", encoding="utf-8")
PY
`,
        );
        chmodSync(fakeRune, 0o755);
        res = runBuild(['--split', '--report-json'], { ...cleanEnv, RUNE_CLI: toPosix(fakeRune) });
        assert.equal(res.status, 0, res.stderr);
        assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz', 'settings.000000000002.wasm -Oz']);
        assert.match(res.stderr, /note: app_bg\.wasm: keeping unoptimized wasm/);
        assert.doesNotMatch(res.stderr, /settings\.000000000002\.wasm: keeping unoptimized wasm/);
        const splitReport = JSON.parse(res.stdout);
        const shippedMain = new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm')));
        assert.deepEqual(shippedMain.subarray(0, rawGood.length), rawGood);
        const shippedChunk = new Uint8Array(readFileSync(join(ws.out, splitReport.split.chunks[0].file)));
        assert.deepEqual(shippedChunk, ozGood);

        // 11) Python-only PATH without node/bun/brotli falls back to gzip-9, and missing wasm-opt fails --opt-by raw.
        if (process.platform !== 'win32') {
            const realPy = spawnSync('bash', ['-c', 'python3 -c "import sys; print(sys.executable)"'], {
                encoding: 'utf8',
            }).stdout.trim();
            if (realPy && realPy.startsWith('/')) {
                const pyBin = join(ws.dir, 'py-only-bin');
                const noBrotliDir = join(ws.dir, 'no-brotli');
                mkdirSync(pyBin, { recursive: true });
                mkdirSync(noBrotliDir, { recursive: true });
                writeFileSync(join(noBrotliDir, 'brotli.py'), 'raise ImportError("brotli disabled")\n');
                for (const tool of ['cargo', 'wasm-bindgen', 'wasm-opt']) {
                    symlinkSync(join(ws.dir, 'bin', tool), join(pyBin, tool));
                }
                writeFileSync(
                    join(pyBin, 'python3'),
                    `#!/usr/bin/env bash\nexport PYTHONPATH="${toPosix(noBrotliDir)}\${PYTHONPATH:+:$PYTHONPATH}"\nexec "${toPosix(realPy)}" "$@"\n`,
                );
                chmodSync(join(pyBin, 'python3'), 0o755);
                for (const tool of [
                    'bash', 'sh', 'env', 'basename', 'dirname', 'cp', 'mv', 'rm', 'mkdir', 'cat',
                    'wc', 'tr', 'sed', 'grep', 'sort', 'find', 'mktemp', 'date', 'chmod', 'ls',
                    'head', 'tail', 'cut', 'uname', 'touch', 'sleep', 'readlink', 'realpath', 'awk',
                ]) {
                    const found = spawnSync('bash', ['-c', `command -v ${tool}`], { encoding: 'utf8' }).stdout.trim();
                    if (found.startsWith('/') && !existsSync(join(pyBin, tool))) {
                        try { symlinkSync(found, join(pyBin, tool)); } catch { /* ignore */ }
                    }
                }
                if (existsSync(join(pyBin, 'bash'))) {
                    writeFileSync(rawPath, rawGood);
                    writeFileSync(ozPath, ozBad);
                    const pyEnv = { ...cleanEnv, PATH: pyBin };
                    res = runBuild(['--size'], pyEnv, join(pyBin, 'bash'));
                    assert.equal(res.status, 0, res.stderr);
                    assert.deepEqual(res.optCalls, ['app_bg.wasm -Oz']);
                    assert.deepEqual(new Uint8Array(readFileSync(join(ws.out, 'app_bg.wasm'))), rawGood);
                    assert.match(
                        res.stderr,
                        new RegExp(`grew gzip size from ${measureGzipSize(rawGood)} to ${measureGzipSize(ozBad)} bytes`),
                    );

                    rmSync(join(pyBin, 'wasm-opt'));
                    res = runBuild(['--opt-by', 'raw'], pyEnv, join(pyBin, 'bash'));
                    assert.notEqual(res.status, 0);
                    assert.match(res.stderr, /wasm-opt not found on PATH; --opt-by raw requires binaryen's wasm-opt/);
                }
            }
        }
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('--help marks --dual-gpu flags deprecated, --dual-gpu warns on stderr, and inline preload script matches predictGpuVariant', async () => {
    const { LAST_VARIANT_STORAGE_KEY, FALLBACK_STORAGE_KEY, predictGpuVariant } = await import('./web-loader.mjs');
    const help = execFileSync('bash', [SCRIPT, '--help'], { encoding: 'utf8' });
    assert.match(help, /--dual-gpu, --split-webgl\r?\n\s+\[deprecated\]/);
    assert.match(help, /--webgl-feature FEATURE\r?\n\s+\[deprecated\]/);
    assert.match(help, /--webgl-lto fat\|thin\s+\[deprecated\]/);

    const ws = makeStubWorkspace();
    try {
        const res = spawnSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.equal(res.status, 0, res.stderr);
        assert.match(res.stderr, /--dual-gpu is deprecated/);
        assert.doesNotMatch(res.stdout, /deprecated/i);

        const loaderHash = sha256_16(join(ws.out, 'loader.js'));
        const gpuJs = sha256_16(join(ws.out, 'app.js'));
        const gpuWasm = sha256_16(join(ws.out, 'app_bg.wasm'));
        const glJs = sha256_16(join(ws.out, 'app-webgl.js'));
        const glWasm = sha256_16(join(ws.out, 'app-webgl_bg.wasm'));

        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.ok(html.includes(`<link rel="modulepreload" href="./loader.js?v=${loaderHash}">`), html);
        assert.ok(!html.includes('chunk-loader.js'), 'non-split --dual-gpu must not preload chunk-loader.js');
        assert.ok(html.includes(`import { bootRune } from './loader.js?v=${loaderHash}';`), html);
        assert.ok(html.includes('await bootRune();'), html);

        const inlineMatch = html.match(/<script>([\s\S]*?)<\/script>/);
        assert.ok(inlineMatch, 'non-split --dual-gpu index.html must emit inline preload script');
        const execInline = (env) => {
            const links = [];
            const fn = new Function('WebAssembly', 'location', 'navigator', 'sessionStorage', 'localStorage', 'document', 'URLSearchParams', inlineMatch[1]);
            fn(
                env.WebAssembly,
                { search: env.search ?? '' },
                env.navigator,
                env.sessionStorage,
                env.localStorage,
                {
                    head: { appendChild(el) { links.push(el); } },
                    createElement() { return {}; },
                },
                URLSearchParams,
            );
            return links;
        };

        // Guarded by WebAssembly APIs, minimal-module compile (CSP), and exact feature probes:
        // no links emitted and zero reads of location.search, sessionStorage, localStorage, or navigator.gpu.
        const { WASM_FEATURE_PROBES } = await import('./web-loader.mjs');
        const makeValidWasm = (overrides = {}) => ({
            validate: () => true,
            compile: async () => ({}),
            instantiate: async () => ({}),
            Module: class MockModule {},
            ...overrides,
        });
        const sameBytes = (a, b) => a && b && a.length === b.length && a.every((v, i) => v === b[i]);
        const runBlocked = (wasmObj) => {
            let touches = 0;
            const spyStore = { getItem() { touches += 1; return null; } };
            const spyLocation = { get search() { touches += 1; return '?renderer=webgpu'; } };
            const spyNav = { get gpu() { touches += 1; return { requestAdapter: () => {} }; } };
            const links = [];
            const fn = new Function('WebAssembly', 'location', 'navigator', 'sessionStorage', 'localStorage', 'document', 'URLSearchParams', inlineMatch[1]);
            fn(
                wasmObj,
                spyLocation,
                spyNav,
                spyStore,
                spyStore,
                {
                    head: { appendChild(el) { links.push(el); } },
                    createElement() { return {}; },
                },
                URLSearchParams,
            );
            return { links, touches };
        };
        const cspError = new WebAssembly.CompileError("Refused to compile or instantiate WebAssembly module because 'wasm-unsafe-eval' is not an allowed source");
        for (const blockedWasm of [
            undefined,
            null,
            {},
            { validate: () => true },
            makeValidWasm({ compile: undefined }),
            makeValidWasm({ instantiate: undefined }),
            makeValidWasm({ Module: undefined }),
            makeValidWasm({ validate: () => false }),
            makeValidWasm({ validate: () => { throw new Error('validate boom'); } }),
            makeValidWasm({ validate: (bytes) => !sameBytes(bytes, WASM_FEATURE_PROBES['bulk-memory']) }),
            makeValidWasm({ Module: class { constructor() { throw cspError; } } }),
        ]) {
            assert.deepEqual(runBlocked(blockedWasm), { links: [], touches: 0 });
        }
        // Real host WebAssembly object passes all default baseline probes and minimal-module compile.
        assert.deepEqual(
            execInline({ WebAssembly: globalThis.WebAssembly, navigator: { gpu: { requestAdapter: () => {} } } }),
            [
                { rel: 'modulepreload', href: `./app.js?v=${gpuJs}` },
                { rel: 'preload', href: `./app_bg.wasm?v=${gpuWasm}`, as: 'fetch', crossOrigin: 'anonymous' },
            ],
        );

        const mkStore = (entries = {}) => {
            const map = new Map(Object.entries(entries));
            return {
                getItem: (k) => (map.has(k) ? map.get(k) : null),
                removeItem: (k) => { map.delete(k); },
                snapshot: () => Object.fromEntries(map),
            };
        };
        const throwStore = { getItem() { throw new Error('blocked'); } };
        const gpuNav = { gpu: { requestAdapter: () => {} } };

        const cases = [
            { search: '?renderer=webgpu', navigator: {}, session: { [FALLBACK_STORAGE_KEY]: '1' }, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgl' } },
            { search: '?renderer=webgl2', navigator: gpuNav, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgpu' } },
            { search: '', navigator: gpuNav, session: { [FALLBACK_STORAGE_KEY]: '1' }, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgpu' } },
            { search: '', navigator: {}, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgpu' } },
            { search: '', navigator: { gpu: {} }, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgpu' } },
            { search: '', navigator: gpuNav, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgl' } },
            { search: '', navigator: gpuNav, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'webgpu' } },
            { search: '', navigator: gpuNav, session: {}, local: {} },
            { search: '', navigator: gpuNav, session: {}, local: { [LAST_VARIANT_STORAGE_KEY]: 'bogus' } },
            { search: '', navigator: gpuNav, throwing: true },
        ];
        for (const c of cases) {
            const ss = c.throwing ? throwStore : mkStore(c.session);
            const ls = c.throwing ? throwStore : mkStore(c.local);
            const expected = predictGpuVariant({
                search: c.search,
                navigator: c.navigator,
                storage: ss,
                localStorage: ls,
            });
            const links = execInline({
                WebAssembly: makeValidWasm(),
                search: c.search,
                navigator: c.navigator,
                sessionStorage: ss,
                localStorage: ls,
            });
            const wantLinks = expected === 'webgl'
                ? [
                    { rel: 'modulepreload', href: `./app-webgl.js?v=${glJs}` },
                    { rel: 'preload', href: `./app-webgl_bg.wasm?v=${glWasm}`, as: 'fetch', crossOrigin: 'anonymous' },
                ]
                : [
                    { rel: 'modulepreload', href: `./app.js?v=${gpuJs}` },
                    { rel: 'preload', href: `./app_bg.wasm?v=${gpuWasm}`, as: 'fetch', crossOrigin: 'anonymous' },
                ];
            assert.deepEqual(links, wantLinks, JSON.stringify(c));
            if (!c.throwing && c.session[FALLBACK_STORAGE_KEY] === '1') {
                assert.equal(ss.snapshot()[FALLBACK_STORAGE_KEY], '1', 'inline preload must not consume fallback marker');
            }
        }

        // Optional scanned target_features (e.g. +simd128) are also probed in the inline --dual-gpu script.
        const simdWasm = makeWasmWithTargetFeatures([['+', 'simd128']]);
        const simdPath = join(ws.dir, 'simd.wasm');
        writeFileSync(simdPath, simdWasm);
        const origCargo = readFileSync(join(ws.dir, 'bin', 'cargo'), 'utf8');
        const patchedCargo = origCargo.replace(
            "printf '\\0asm\\1\\0\\0\\0' > \"$artifact_dir/demo.wasm\"",
            `cp "${toPosix(simdPath)}" "$artifact_dir/demo.wasm"`,
        );
        assert.notEqual(patchedCargo, origCargo, 'expected cargo stub to contain demo.wasm write');
        writeFileSync(join(ws.dir, 'bin', 'cargo'), patchedCargo);
        chmodSync(join(ws.dir, 'bin', 'cargo'), 0o755);
        const simdOut = join(ws.dir, 'out-simd');
        const simdRes = spawnSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--out', simdOut], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.equal(simdRes.status, 0, simdRes.stderr);
        const simdHtml = readFileSync(join(simdOut, 'index.html'), 'utf8');
        const simdInline = simdHtml.match(/<script>([\s\S]*?)<\/script>/);
        assert.ok(simdInline);
        let simdTouches = 0;
        const simdLinks = [];
        new Function('WebAssembly', 'location', 'navigator', 'sessionStorage', 'localStorage', 'document', 'URLSearchParams', simdInline[1])(
            makeValidWasm({ validate: (bytes) => !sameBytes(bytes, WASM_FEATURE_PROBES.simd128) }),
            { get search() { simdTouches += 1; return ''; } },
            { get gpu() { simdTouches += 1; return { requestAdapter: () => {} }; } },
            { getItem() { simdTouches += 1; return null; } },
            { getItem() { simdTouches += 1; return null; } },
            { head: { appendChild(el) { simdLinks.push(el); } }, createElement() { return {}; } },
            URLSearchParams,
        );
        assert.deepEqual(simdLinks, []);
        assert.equal(simdTouches, 0);
        writeFileSync(join(ws.dir, 'bin', 'cargo'), origCargo);
        chmodSync(join(ws.dir, 'bin', 'cargo'), 0o755);

        // --report-json stdout stays pure JSON even with the deprecation note on stderr.
        const jsonRes = spawnSync('bash', [SCRIPT, 'demo', '--dual-gpu', '--report-json', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.equal(jsonRes.status, 0, jsonRes.stderr);
        assert.match(jsonRes.stderr, /--dual-gpu is deprecated/);
        assert.doesNotThrow(() => JSON.parse(jsonRes.stdout));
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-build strips CR from python3 and wasm-bindgen stdout and preserves a python3 shell function (#10290)', () => {
    const ws = makeStubWorkspace();
    try {
        const realPy = spawnSync('bash', ['-c', 'command -v python3'], {
            encoding: 'utf8',
            env: ws.env,
        }).stdout.trim();
        assert.ok(realPy, 'expected python3 on PATH');

        const bin = join(ws.dir, 'bin');
        const target = join(ws.dir, 'target');
        const cargoArgsPath = join(ws.dir, 'cargo-args');
        const bindgenArgsPath = join(ws.dir, 'bindgen-args');

        const writeCrlfCargo = (packages) => {
            const meta = JSON.stringify({
                workspace_root: ws.dir,
                target_directory: target,
                packages,
            });
            const cargoPath = join(bin, 'cargo');
            writeFileSync(
                cargoPath,
                `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "metadata" ]]; then
    cat <<'JSON' | awk '{ printf "%s\\r\\n", $0 }'
${meta}
JSON
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then
    printf '%s\\n' "$@" >> "${toPosix(cargoArgsPath)}"
    printf -- '---\\n' >> "${toPosix(cargoArgsPath)}"
    profile=release
    for ((i = 1; i <= $#; i++)); do
        if [[ "\${!i}" == "--profile" ]]; then
            next=$((i + 1))
            profile="\${!next}"
        fi
    done
    artifact_dir="${toPosix(target)}/wasm32-unknown-unknown/\${profile}"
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
        };

        const bindgenPath = join(bin, 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then
    printf 'wasm-bindgen 0.2.129\\r\\n'
    exit 0
fi
printf '%s\\n' "$@" >> "${toPosix(bindgenArgsPath)}"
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
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(bindgenPath, 0o755);

        const pyPath = join(bin, 'python3');
        writeFileSync(
            pyPath,
            `#!/usr/bin/env bash
set -euo pipefail
"${toPosix(realPy)}" "$@" | tr -d '\\r' | awk '{ printf "%s\\r\\n", $0 }'
`,
        );
        chmodSync(pyPath, 0o755);

        // 1) --dev with transitive workspace path dependencies and a bin target (verifies kind/name/root/target/members/version).
        writeCrlfCargo([
            {
                name: 'demo',
                manifest_path: join(ws.dir, 'Cargo.toml'),
                dependencies: [
                    { name: 'dep-a', path: join(ws.dir, 'dep-a'), kind: null },
                    { name: 'dep-dev', path: join(ws.dir, 'dep-dev'), kind: 'dev' },
                    { name: 'ext-crate', path: null, kind: null },
                ],
                targets: [{ name: 'demo', kind: ['bin'], crate_types: ['bin'] }],
            },
            {
                name: 'dep-a',
                manifest_path: join(ws.dir, 'dep-a', 'Cargo.toml'),
                dependencies: [{ name: 'dep-b', path: join(ws.dir, 'dep-b'), kind: null }],
                targets: [{ name: 'dep_a', kind: ['lib'], crate_types: ['rlib'] }],
            },
            {
                name: 'dep-b',
                manifest_path: join(ws.dir, 'dep-b', 'Cargo.toml'),
                dependencies: [],
                targets: [{ name: 'dep_b', kind: ['lib'], crate_types: ['rlib'] }],
            },
            {
                name: 'dep-dev',
                manifest_path: join(ws.dir, 'dep-dev', 'Cargo.toml'),
                dependencies: [],
                targets: [{ name: 'dep_dev', kind: ['lib'], crate_types: ['rlib'] }],
            },
        ]);

        const devRes = spawnSync('bash', [SCRIPT, 'demo', '--dev', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.equal(devRes.status, 0, devRes.stderr);
        assert.equal(devRes.stdout.includes('\r'), false, 'dev stdout must not contain CR bytes');

        const cargoArgsBuf = readFileSync(cargoArgsPath);
        assert.equal(cargoArgsBuf.includes(0x0d), false, 'cargo args must not contain CR bytes');
        const cargoArgs = cargoArgsBuf.toString('utf8').split('\n');
        assert.ok(cargoArgs.includes('--bin'), 'expected --bin target selection');
        assert.ok(cargoArgs.includes('demo'), 'expected demo binary name');
        assert.deepEqual(
            cargoArgs.filter((a) => a.startsWith('profile.web-dev.package.')),
            [
                'profile.web-dev.package."*".opt-level=1',
                'profile.web-dev.package."dep-a".opt-level=1',
                'profile.web-dev.package."dep-b".opt-level=1',
            ],
        );

        const bindgenArgsBuf = readFileSync(bindgenArgsPath);
        assert.equal(bindgenArgsBuf.includes(0x0d), false, 'wasm-bindgen args must not contain CR bytes');
        assert.ok(
            bindgenArgsBuf.toString('utf8').split('\n').some((a) => a.endsWith('/wasm32-unknown-unknown/web-dev/demo.wasm')),
            'expected wasm-bindgen to receive the web-dev demo.wasm artifact path',
        );
        const devHtmlBuf = readFileSync(join(ws.out, 'index.html'));
        assert.equal(devHtmlBuf.includes(0x0d), false, 'index.html must not contain CR bytes');

        // 2) Release build keeps print_wasm_sizes stdout and cache-busting hashes free of CR bytes.
        const relOut = join(ws.dir, 'out-rel');
        const relRes = spawnSync('bash', [SCRIPT, 'demo', '--out', relOut], {
            cwd: ws.dir,
            env: ws.env,
            encoding: 'utf8',
        });
        assert.equal(relRes.status, 0, relRes.stderr);
        assert.equal(relRes.stdout.includes('\r'), false, 'release stdout must not contain CR bytes');
        const relHtml = readFileSync(join(relOut, 'index.html'), 'utf8');
        assert.equal(relHtml.includes('\r'), false, 'release index.html must not contain CR bytes');
        assert.ok(relHtml.includes(`./app.js?v=${sha256_16(join(relOut, 'app.js'))}`));
        assert.ok(relHtml.includes(`./app_bg.wasm?v=${sha256_16(join(relOut, 'app_bg.wasm'))}`));

        // 3) Sourcing with a caller-defined CRLF python3() function and no workspace deps must use the function and emit no blank/CR package --config.
        writeCrlfCargo([
            {
                name: 'demo',
                manifest_path: join(ws.dir, 'Cargo.toml'),
                dependencies: [],
                targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
            },
        ]);
        rmSync(cargoArgsPath);
        writeFileSync(
            pyPath,
            '#!/usr/bin/env bash\necho "shadowed python3 binary was invoked" >&2\nexit 99\n',
        );
        chmodSync(pyPath, 0o755);

        const fnOut = join(ws.dir, 'out-fn');
        const fnRes = spawnSync(
            'bash',
            [
                '-c',
                '__test_real_py=$1; __test_script=$2; __test_out=$3; python3() { "$__test_real_py" "$@" | tr -d \'\\r\' | awk \'{ printf "%s\\r\\n", $0 }\'; }; source "$__test_script" demo --dev --out "$__test_out"',
                'bash',
                toPosix(realPy),
                toPosix(SCRIPT),
                toPosix(fnOut),
            ],
            { cwd: ws.dir, env: ws.env, encoding: 'utf8' },
        );
        assert.equal(fnRes.status, 0, fnRes.stderr);
        const fnCargoBuf = readFileSync(cargoArgsPath);
        assert.equal(fnCargoBuf.includes(0x0d), false, 'cargo args must not contain CR bytes with python3 shell function');
        assert.deepEqual(
            fnCargoBuf.toString('utf8').split('\n').filter((a) => a.startsWith('profile.web-dev.package.')),
            ['profile.web-dev.package."*".opt-level=1'],
        );
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-chunk-loader.mjs scopes __runeBuildId ownership to the active __runeSplitLoad hook', async () => {
    const { createSplitLoader, installSplitLoader } = await import('./web-chunk-loader.mjs');
    const idA = '0123456789abcdef';
    const idB = 'fedcba9876543210';

    // 1) Destroying an older loader with the same build ID leaves the replacement's build ID intact.
    {
        const target = {};
        const a = installSplitLoader({}, { global: target, manifest: { build_id: idA }, mainBuildId: idA });
        const b = installSplitLoader({}, { global: target, manifest: { build_id: idA }, mainBuildId: idA });
        const active = target.__runeSplitLoad;
        a.destroy();
        assert.equal(target.__runeSplitLoad, active);
        assert.equal(target.__runeBuildId, idA);
        b.destroy();
        assert.equal('__runeSplitLoad' in target, false);
        assert.equal('__runeBuildId' in target, false);
    }

    // 2) Late bindMain() from a superseded loader cannot overwrite the active loader's build ID.
    {
        const target = {};
        const a = createSplitLoader({ global: target, manifest: { build_id: idA }, mainBuildId: idA });
        const b = installSplitLoader({}, { global: target, manifest: { build_id: idB }, mainBuildId: idB });
        a.bindMain({});
        assert.equal(target.__runeBuildId, idB);
        a.destroy();
        assert.equal(target.__runeBuildId, idB);
        b.destroy();
        assert.equal('__runeBuildId' in target, false);
    }

    // 3) Replacing a loader clears its stale build ID before the replacement binds, but keeps an unrelated value.
    {
        const target = {};
        const a = installSplitLoader({}, { global: target, manifest: { build_id: idA }, mainBuildId: idA });
        assert.equal(target.__runeBuildId, idA);
        const b = createSplitLoader({ global: target, manifest: { build_id: idB }, mainBuildId: idB });
        assert.equal('__runeBuildId' in target, false);
        b.bindMain({});
        assert.equal(target.__runeBuildId, idB);
        target.__runeBuildId = 'custom-external';
        const c = createSplitLoader({ global: target, manifest: { build_id: idA }, mainBuildId: idA });
        assert.equal(target.__runeBuildId, 'custom-external');
        a.destroy();
        b.destroy();
        c.destroy();
        assert.equal(target.__runeBuildId, 'custom-external');
    }

    // 4) Non-writable __runeSplitLoad leaves the previous hook and its build ID intact.
    {
        const target = {};
        const a = installSplitLoader({}, { global: target, manifest: { build_id: idA }, mainBuildId: idA });
        const active = target.__runeSplitLoad;
        Object.defineProperty(target, '__runeSplitLoad', { value: active, writable: false, configurable: true });
        const b = createSplitLoader({ global: target, manifest: { build_id: idB }, mainBuildId: idB });
        assert.equal(target.__runeSplitLoad, active);
        assert.equal(target.__runeBuildId, idA);
        b.destroy();
        a.destroy();
    }
});

test('--split strips internal split-bridge declarations using exact generated names while preserving colliding public exports and non-split builds', () => {
    const ws = makeStubWorkspace();
    try {
        const uleb = (n) => {
            const out = [];
            do {
                let b = n & 0x7f;
                n >>>= 7;
                if (n) b |= 0x80;
                out.push(b);
            } while (n);
            return out;
        };
        const encodeSec = (id, payload) => [id, ...uleb(payload.length), ...payload];
        const encodeStr = (s) => {
            const b = [...Buffer.from(s, 'utf8')];
            return [...uleb(b.length), ...b];
        };
        const buildExportWasm = (exports) => {
            const expPayload = [...uleb(exports.length)];
            for (const [name, kind, idx] of exports) {
                expPayload.push(...encodeStr(name), kind, ...uleb(idx));
            }
            return Buffer.from([
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
                ...encodeSec(1, [0x01, 0x60, 0x00, 0x00]),
                ...encodeSec(3, [0x02, 0x00, 0x00]),
                ...encodeSec(4, [0x01, 0x70, 0x00, 0x01]),
                ...encodeSec(5, [0x01, 0x00, 0x01]),
                ...encodeSec(6, [0x02, 0x7f, 0x01, 0x41, 0x00, 0x0b, 0x7f, 0x00, 0x41, 0x01, 0x0b]),
                ...encodeSec(7, expPayload),
                ...encodeSec(10, [0x02, 0x02, 0x00, 0x0b, 0x02, 0x00, 0x0b]),
            ]);
        };
        const preWasm = join(ws.dir, 'pre-split.wasm');
        const mainWasm = join(ws.dir, 'main-split.wasm');
        const publicExports = [
            ['memory', 2, 0],
            ['start', 0, 0],
            ['a}b', 0, 0],
            ['_mHsiBWzYr', 0, 0],
            ['_myHandler', 0, 0],
            ['_getStatus', 0, 0],
            ['_s9Z8y7X6w', 0, 0],
        ];
        writeFileSync(
            preWasm,
            buildExportWasm([...publicExports, ['__rune_split_guard_alpha_deadbeef', 3, 1]]),
        );
        writeFileSync(
            mainWasm,
            buildExportWasm([
                ...publicExports,
                ['_mHsiBWzYr_1', 0, 1],
                ['_m0A1b2C3d', 0, 1],
                ['_g1a2B3c4D', 3, 1],
                ['__indirect_function_table', 1, 0],
                ['__stack_pointer', 3, 0],
                ['__rune_host_0', 0, 0],
                ['__rune_gen_5', 0, 0],
                ['__rune_main_fn_4', 0, 0],
            ]),
        );

        const cargoPath = join(ws.dir, 'bin', 'cargo');
        const origCargo = readFileSync(cargoPath, 'utf8');
        const splitBranch = `if [[ "\${1:-}" == "run" ]]; then
    while (($#)) && [[ "$1" != "split" ]]; do shift; done
    shift
    if [[ "\${1:-}" == "--finalize-manifest" ]]; then
        exit 0
    fi
    out_dir=""
    while (($#)); do
        case "$1" in
            --out-dir) out_dir="$2"; shift 2 ;;
            *) shift ;;
        esac
    done
    mkdir -p "$out_dir"
    cp "${toPosix(mainWasm)}" "$out_dir/main.wasm"
    cat > "$out_dir/split-manifest.json" <<'MANIFEST'
{
  "build_id": "0123456789abcdef",
  "main": { "file": "main.wasm", "hash": "0000000000000000000000000000000000000000000000000000000000000000", "raw_bytes": 8, "brotli_bytes": null },
  "shared": null,
  "chunks": []
}
MANIFEST
    exit 0
fi
if [[ "\${1:-}" == "build" ]]; then`;
        const patchedCargo = origCargo
            .replace('if [[ "${1:-}" == "build" ]]; then', splitBranch)
            .replace(
                "printf '\\0asm\\1\\0\\0\\0' > \"$artifact_dir/demo.wasm\"",
                `cp "${toPosix(preWasm)}" "$artifact_dir/demo.wasm"`,
            );
        assert.ok(patchedCargo.includes(toPosix(preWasm)), 'cargo stub must copy pre-split wasm');
        writeFileSync(cargoPath, patchedCargo);
        chmodSync(cargoPath, 0o755);

        const bindgenPath = join(ws.dir, 'bin', 'wasm-bindgen');
        writeFileSync(
            bindgenPath,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=; out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'let wasm;\nexport default async function init() { return wasm; }\n' > "$out_dir/\${out_name}.js"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
cat <<'DTS' > "$out_dir/\${out_name}.d.ts"
export class Widget {
  readonly __stack_pointer: number;
}
export interface InitOutput {
  readonly memory: WebAssembly.Memory;
  readonly __indirect_function_table: WebAssembly.Table;
  readonly __stack_pointer: WebAssembly.Global;
  readonly _mHsiBWzYr: () => void;
  readonly _mHsiBWzYr_1: () => void;
  readonly _myHandler: () => void;
  readonly _getStatus: () => void;
  readonly _s9Z8y7X6w: () => void;
  readonly "a}b": number;
  // } decoy line-comment brace
  /*
  } decoy block-comment brace
  */
  readonly _m0A1b2C3d: (a: number) => number;
  readonly _g1a2B3c4D: WebAssembly.Global;
  readonly __rune_main_legacy: () => void;
  readonly "__rune_main_core::ptr": () => void;
  readonly __rune_shared_legacy: () => void;
  readonly __rune_host_0: () => void;
  readonly __rune_gen_5: () => void;
  readonly __rune_split_guard_alpha_deadbeef: WebAssembly.Global;
  readonly start: () => void;
  readonly _myHelper: () => void;
}
export default function init(): Promise<InitOutput>;
DTS
cat <<'BGDTS' > "$out_dir/\${out_name}_bg.wasm.d.ts"
export const memory: WebAssembly.Memory;
export const __indirect_function_table: WebAssembly.Table;
export const __stack_pointer: WebAssembly.Global;
export function _mHsiBWzYr(): void;
export function _mHsiBWzYr_1(): void;
export function _myHandler(): void;
export function _getStatus(): void;
export function _s9Z8y7X6w(): void;
export function _m0A1b2C3d(a: number): number;
export const _g1a2B3c4D: WebAssembly.Global;
export function __rune_host_0(): void;
export function __rune_gen_5(): void;
export function __rune_main_fn_4(): void;
export function start(): void;
export function _myHelper(): void;
BGDTS
`,
        );
        chmodSync(bindgenPath, 0o755);

        execFileSync('bash', [SCRIPT, 'demo', '--split', '--opt-level', 'none', '--no-html', '--out', ws.out], {
            cwd: ws.dir,
            env: ws.env,
        });
        const dts = readFileSync(join(ws.out, 'app.d.ts'), 'utf8');
        const bgDts = readFileSync(join(ws.out, 'app_bg.wasm.d.ts'), 'utf8');
        const initOutput = dts.slice(dts.indexOf('export interface InitOutput'));
        for (const forbidden of [
            '_mHsiBWzYr_1', '_m0A1b2C3d', '_g1a2B3c4D',
            '__rune_main_', '__rune_shared_', '__rune_host_', '__rune_gen_', '__rune_split_guard_',
            '__indirect_function_table', '__stack_pointer',
        ]) {
            assert.ok(!initOutput.includes(forbidden), `InitOutput must strip ${forbidden}:\n${dts}`);
            assert.ok(!bgDts.includes(forbidden), `app_bg.wasm.d.ts must strip ${forbidden}:\n${bgDts}`);
        }
        assert.ok(dts.includes('readonly __stack_pointer: number;'), 'class fields outside InitOutput must stay untouched');
        assert.ok(initOutput.includes('readonly "a}b": number;'), 'quoted brace export inside InitOutput must be preserved');
        for (const kept of ['memory', 'start', '_mHsiBWzYr', '_myHandler', '_getStatus', '_s9Z8y7X6w', '_myHelper']) {
            const re = new RegExp(`\\b${kept}\\b`);
            assert.match(initOutput, re, `InitOutput must keep ${kept}:\n${dts}`);
            assert.match(bgDts, re, `app_bg.wasm.d.ts must keep ${kept}:\n${bgDts}`);
        }
        assert.ok(dts.includes('export function releaseInstance(): void;'));
        assert.ok(!bgDts.includes('releaseInstance'));

        // Malformed pre-split Wasm (truncated trailing section or invalid UTF-8 export name) falls
        // back to an empty diff set so neither `_myHandler` nor diff-only `_m0A1b2C3d` is stripped.
        const validPre = readFileSync(preWasm);
        const badUtf8Pre = Buffer.concat([
            Buffer.from([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]),
            Buffer.from(encodeSec(7, [0x01, 0x02, 0xff, 0xfe, 0x00, 0x00])),
        ]);
        for (const [label, badBytes] of [
            ['truncated', Buffer.concat([validPre, Buffer.from([0x00, 0x05, 0x01])])],
            ['bad-utf8', badUtf8Pre],
        ]) {
            writeFileSync(preWasm, badBytes);
            const badOut = join(ws.dir, `bad-${label}`);
            execFileSync('bash', [SCRIPT, 'demo', '--split', '--opt-level', 'none', '--no-html', '--out', badOut], {
                cwd: ws.dir,
                env: ws.env,
            });
            const badDts = readFileSync(join(badOut, 'app.d.ts'), 'utf8');
            const badBgDts = readFileSync(join(badOut, 'app_bg.wasm.d.ts'), 'utf8');
            assert.match(badDts, /\b_myHandler\b/, `${label}: app.d.ts must keep _myHandler`);
            assert.match(badBgDts, /\b_myHandler\b/, `${label}: app_bg.wasm.d.ts must keep _myHandler`);
            assert.match(badDts, /\b_m0A1b2C3d\b/, `${label}: app.d.ts must keep _m0A1b2C3d`);
            assert.match(badBgDts, /\b_m0A1b2C3d\b/, `${label}: app_bg.wasm.d.ts must keep _m0A1b2C3d`);
        }
        writeFileSync(preWasm, validPre);

        // Non-split builds leave `.d.ts` declarations untouched aside from appending releaseInstance().
        const singleOut = join(ws.dir, 'single-out');
        execFileSync('bash', [SCRIPT, 'demo', '--opt-level', 'none', '--no-html', '--out', singleOut], {
            cwd: ws.dir,
            env: ws.env,
        });
        const singleDts = readFileSync(join(singleOut, 'app.d.ts'), 'utf8');
        assert.ok(singleDts.includes('__indirect_function_table'));
        assert.ok(singleDts.includes('_mHsiBWzYr_1'));
        assert.ok(singleDts.includes('memory'));
        assert.ok(singleDts.includes('export function releaseInstance(): void;'));
    } finally {
        rmSync(ws.dir, { recursive: true, force: true });
    }
});

test('web-build encodes paths with spaces and respects CARGO_ENCODED_RUSTFLAGS precedence across main, split, build-std, and guest builds (#10889)', () => {
    const SEP = '\x1f';
    const tmpBase = mkdtempSync(join(tmpdir(), 'rune-web-build-spaces-'));
    try {
        const runeRoot = join(tmpBase, 'Rune Projects', 'rune checkout');
        const homeDir = join(tmpBase, 'Home Dir', 'dev user');
        const cargoHome = join(tmpBase, 'Cargo Home', 'cache dir');
        const targetDir = join(runeRoot, 'target dir');
        const binDir = join(tmpBase, 'stub bin');
        mkdirSync(runeRoot, { recursive: true });
        mkdirSync(homeDir, { recursive: true });
        mkdirSync(cargoHome, { recursive: true });
        mkdirSync(binDir, { recursive: true });

        writeFileSync(join(runeRoot, 'Cargo.lock'), '[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n');
        writeFileSync(join(runeRoot, 'Cargo.toml'), '[package]\nname = "demo"\nversion = "0.1.0"\n');

        const depEntries = [];
        for (const [crateName, guestName] of [
            ['rune-mermaid', 'mermaid-wasm'],
            ['rune-spell', 'spell-wasm'],
        ]) {
            const srcFile = join(runeRoot, 'crates', crateName, 'src', 'wasm_host.rs');
            mkdirSync(join(runeRoot, 'crates', crateName, 'src'), { recursive: true });
            writeFileSync(srcFile, '');
            mkdirSync(join(runeRoot, 'tools', guestName), { recursive: true });
            writeFileSync(join(runeRoot, 'tools', guestName, 'Cargo.toml'), '[package]\nname = "stub"\n');
            depEntries.push(toPosix(srcFile).replace(/ /g, '\\ '));
        }

        const logPath = join(tmpBase, 'calls.jsonl');
        const depFileFlag = join(tmpBase, 'emit-guests');
        const metaJson = JSON.stringify({
            workspace_root: runeRoot,
            target_directory: targetDir,
            packages: [
                {
                    name: 'demo',
                    id: 'demo 0.1.0',
                    manifest_path: join(runeRoot, 'Cargo.toml'),
                    dependencies: [],
                    targets: [{ name: 'demo', kind: ['cdylib'], crate_types: ['cdylib'] }],
                },
            ],
        });

        const cargoStubPy = join(binDir, 'cargo_stub.py');
        writeFileSync(
            cargoStubPy,
            `import json, os, pathlib, sys
args = sys.argv[1:]
log_path = pathlib.Path(${JSON.stringify(logPath)})
record = {
    "cmd": args[0] if args else "",
    "argv": args,
    "has_encoded": "CARGO_ENCODED_RUSTFLAGS" in os.environ,
    "encoded": os.environ.get("CARGO_ENCODED_RUSTFLAGS"),
    "has_rustflags": "RUSTFLAGS" in os.environ,
    "rustflags": os.environ.get("RUSTFLAGS"),
}
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(record) + "\\n")
if args and args[0] == "metadata":
    sys.stdout.write(${JSON.stringify(metaJson)})
    sys.exit(0)
if args and args[0] == "build":
    manifest = None
    tdir = None
    for i, a in enumerate(args):
        if a == "--manifest-path" and i + 1 < len(args):
            manifest = args[i + 1]
        elif a == "--target-dir" and i + 1 < len(args):
            tdir = pathlib.Path(args[i + 1])
    if manifest and tdir:
        out = tdir / "wasm32-unknown-unknown" / "release"
        out.mkdir(parents=True, exist_ok=True)
        name = "mermaid_wasm.wasm" if "mermaid-wasm" in manifest else "spell_wasm.wasm"
        (out / name).write_bytes(b"\\x00asm\\x01\\x00\\x00\\x00")
    else:
        out = pathlib.Path(${JSON.stringify(targetDir)}) / "wasm32-unknown-unknown" / "release"
        out.mkdir(parents=True, exist_ok=True)
        (out / "demo.wasm").write_bytes(b"\\x00asm\\x01\\x00\\x00\\x00")
        dep = "demo.wasm: ${depEntries.join(' ')}\\n" if pathlib.Path(${JSON.stringify(depFileFlag)}).exists() else ""
        (out / "demo.d").write_text(dep, encoding="utf-8")
    sys.exit(0)
`,
        );
        const cargoBin = join(binDir, 'cargo');
        writeFileSync(cargoBin, '#!/bin/sh\nexec python3 "$FAKE_CARGO_PY" "$@"\n');
        chmodSync(cargoBin, 0o755);

        const wbBin = join(binDir, 'wasm-bindgen');
        writeFileSync(
            wbBin,
            `#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir="" out_name="app"
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir"
printf 'export default function init() {}\\n' > "$out_dir/\${out_name}.js"
printf '\\0asm\\1\\0\\0\\0' > "$out_dir/\${out_name}_bg.wasm"
`,
        );
        chmodSync(wbBin, 0o755);

        const sysroot = join(tmpBase, 'fake sysroot');
        mkdirSync(join(sysroot, 'lib', 'rustlib', 'src', 'rust', 'library', 'std'), { recursive: true });
        writeFileSync(join(sysroot, 'lib', 'rustlib', 'src', 'rust', 'library', 'std', 'Cargo.toml'), '[package]\nname = "std"\n');
        const rustcBin = join(binDir, 'rustc');
        writeFileSync(
            rustcBin,
            `#!/usr/bin/env bash
if [[ "\${1:-}" == "-vV" ]]; then echo "release: 1.99.0-nightly"; exit 0; fi
if [[ "\${1:-}" == "--print" && "\${2:-}" == "sysroot" ]]; then printf '%s\\n' ${JSON.stringify(sysroot)}; exit 0; fi
`,
        );
        chmodSync(rustcBin, 0o755);

        const runeStubPy = join(binDir, 'rune_stub.py');
        writeFileSync(
            runeStubPy,
            `import json, os, pathlib, sys
args = sys.argv[1:]
with pathlib.Path(${JSON.stringify(logPath)}).open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"cmd": "rune", "encoded": os.environ.get("CARGO_ENCODED_RUSTFLAGS"), "rustflags": os.environ.get("RUSTFLAGS")}) + "\\n")
if "--finalize-manifest" in args:
    sys.exit(0)
stage = pathlib.Path(args[args.index("--out-dir") + 1])
stage.mkdir(parents=True, exist_ok=True)
(stage / "main.wasm").write_bytes(b"\\x00asm\\x01\\x00\\x00\\x00")
(stage / "split-manifest.json").write_text(json.dumps({"main": {"file": "main.wasm"}, "chunks": []}), encoding="utf-8")
`,
        );
        const runeBin = join(binDir, 'rune');
        writeFileSync(runeBin, '#!/bin/sh\nexec python3 "$FAKE_RUNE_PY" "$@"\n');
        chmodSync(runeBin, 0o755);

        const runCase = (cliArgs, extraEnv, { withGuests = true, outSub = 'Out Dir' } = {}) => {
            writeFileSync(logPath, '');
            if (withGuests) writeFileSync(depFileFlag, '1');
            else if (existsSync(depFileFlag)) rmSync(depFileFlag);
            const env = { ...process.env };
            for (const k of Object.keys(env)) {
                if (
                    k.startsWith('CARGO_PROFILE_RELEASE_')
                    || k === 'RUSTFLAGS'
                    || k === 'CARGO_ENCODED_RUSTFLAGS'
                    || k === 'MERMAID_WASM'
                    || k === 'SPELL_WASM'
                ) {
                    delete env[k];
                }
            }
            Object.assign(env, {
                HOME: homeDir,
                CARGO_HOME: cargoHome,
                CARGO: cargoBin,
                RUSTC: rustcBin,
                RUNE_CLI: runeBin,
                FAKE_CARGO_PY: cargoStubPy,
                FAKE_RUNE_PY: runeStubPy,
                RUSTUP_TOOLCHAIN: 'test-toolchain',
                PATH: `${binDir}${delimiter}${process.env.PATH || ''}`,
                ...extraEnv,
            });
            const outDir = join(tmpBase, outSub);
            execFileSync('bash', [SCRIPT, 'demo', ...cliArgs, '--no-html', '--out', outDir], {
                cwd: runeRoot,
                env,
                encoding: 'utf8',
                stdio: 'pipe',
            });
            return readFileSync(logPath, 'utf8')
                .trim()
                .split(/\r?\n/)
                .filter(Boolean)
                .map((line) => JSON.parse(line));
        };

        const posixRoot = toPosix(runeRoot);
        const posixHome = toPosix(homeDir);
        const posixCargoHome = toPosix(cargoHome);

        // 1) Default release + RUSTFLAGS + spaces in HOME, CARGO_HOME, and runeRoot (main + mermaid + spell).
        {
            const calls = runCase([], { RUSTFLAGS: '-D warnings' }, { outSub: 'Out Release' });
            const builds = calls.filter((c) => c.cmd === 'build');
            assert.equal(builds.length, 3);
            const baseRemaps = ['-D', 'warnings', `--remap-path-prefix=${posixHome}=/home`, `--remap-path-prefix=${posixCargoHome}=/cargo`];
            for (const b of builds) {
                assert.equal(b.has_encoded, true);
                assert.equal(b.has_rustflags, false);
            }
            assert.deepEqual(builds[0].encoded.split(SEP), baseRemaps);
            assert.deepEqual(builds[1].encoded.split(SEP), [...baseRemaps, `--remap-path-prefix=${posixRoot}=/rune`, '-C', 'link-arg=--max-memory=67108864']);
            assert.deepEqual(builds[2].encoded.split(SEP), [...baseRemaps, `--remap-path-prefix=${posixRoot}=/rune`, '-C', 'link-arg=--max-memory=268435456']);
        }

        // 2) --build-std + caller CARGO_ENCODED_RUSTFLAGS overrides RUSTFLAGS (main + mermaid + spell).
        {
            const existing = ['--remap-path-prefix=/my dir=/m', '-D', 'warnings'];
            const calls = runCase(
                ['--build-std'],
                { CARGO_ENCODED_RUSTFLAGS: existing.join(SEP), RUSTFLAGS: '--must-be-ignored' },
                { outSub: 'Out BuildStd' },
            );
            const builds = calls.filter((c) => c.cmd === 'build');
            assert.equal(builds.length, 3);
            const baseRemaps = [...existing, `--remap-path-prefix=${posixHome}=/home`, `--remap-path-prefix=${posixCargoHome}=/cargo`];
            for (const b of builds) {
                assert.equal(b.has_encoded, true);
                assert.equal(b.has_rustflags, false);
            }
            assert.deepEqual(builds[0].encoded.split(SEP), [...baseRemaps, '-Z', 'unstable-options', '-C', 'panic=immediate-abort', '-Z', 'location-detail=none']);
            assert.deepEqual(builds[1].encoded.split(SEP), [...baseRemaps, `--remap-path-prefix=${posixRoot}=/rune`, '-C', 'link-arg=--max-memory=67108864']);
            assert.deepEqual(builds[2].encoded.split(SEP), [...baseRemaps, `--remap-path-prefix=${posixRoot}=/rune`, '-C', 'link-arg=--max-memory=268435456']);
        }

        // 3) --split + caller CARGO_ENCODED_RUSTFLAGS overrides RUSTFLAGS and keeps host rune-cli isolated.
        {
            const existing = ['--remap-path-prefix=/my dir=/m', '-D', 'warnings'];
            const calls = runCase(
                ['--split'],
                { CARGO_ENCODED_RUSTFLAGS: existing.join(SEP), RUSTFLAGS: '--must-be-ignored' },
                { withGuests: false, outSub: 'Out Split' },
            );
            const builds = calls.filter((c) => c.cmd === 'build');
            assert.equal(builds.length, 1);
            assert.equal(builds[0].has_encoded, true);
            assert.equal(builds[0].has_rustflags, false);
            assert.deepEqual(builds[0].encoded.split(SEP), [
                ...existing,
                `--remap-path-prefix=${posixHome}=/home`,
                `--remap-path-prefix=${posixCargoHome}=/cargo`,
                '--cfg',
                'rune_wasm_split',
                '-C',
                'link-arg=--emit-relocs',
                '-C',
                'link-arg=--no-merge-data-segments',
            ]);
            const runeCalls = calls.filter((c) => c.cmd === 'rune');
            assert.ok(runeCalls.length >= 1);
            for (const rc of runeCalls) {
                assert.equal(rc.encoded, existing.join(SEP));
            }
        }
    } finally {
        rmSync(tmpBase, { recursive: true, force: true });
    }
});