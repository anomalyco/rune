import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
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
        assert.deepEqual(manifest1, ['app.js', 'app_bg.wasm']);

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

        // Build 1: math enabled -> installs Rune math assets beside math/custom.txt without deleting it.
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(readFileSync(join(ws.out, 'math', 'custom.txt'), 'utf8'), 'keep-me-even-with-math\n');
        assert.equal(readFileSync(join(ws.out, 'math', 'ratex-math.wasm.deflate'), 'utf8'), 'rune-ratex-bytes');
        assert.equal(readFileSync(join(ws.out, 'math', 'katex-fonts.pack.deflate'), 'utf8'), 'rune-katex-bytes');
        const manifestWithMath = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifestWithMath, [
            'app.js',
            'app_bg.wasm',
            'math/katex-fonts.pack.deflate',
            'math/ratex-math.wasm.deflate',
        ]);

        // Build 2: math disabled -> prunes only Rune's math files while keeping math/ and math/custom.txt.
        rmSync(mathEnabledFlag);
        execFileSync('bash', [SCRIPT, 'demo', '--out', ws.out], { cwd: ws.dir, env: ws.env });
        assert.equal(existsSync(join(ws.out, 'math', 'ratex-math.wasm.deflate')), false);
        assert.equal(existsSync(join(ws.out, 'math', 'katex-fonts.pack.deflate')), false);
        assert.equal(readFileSync(join(ws.out, 'math', 'custom.txt'), 'utf8'), 'keep-me-even-with-math\n');
        const manifestWithoutMath = readFileSync(join(ws.out, '.rune-web-build-manifest'), 'utf8').trim().split(/\r?\n/);
        assert.deepEqual(manifestWithoutMath, ['app.js', 'app_bg.wasm']);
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
            [['demo', '--split', '--dev'], /--split is release-only and cannot be combined with --dev/],
            [['demo', '--split', '--dual-gpu'], /--split cannot be combined with --dual-gpu/],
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
        env | grep -E '^(CARGO_PROFILE_RELEASE_|RUSTFLAGS=)' | sort || true
    } > "${toPosix(cargoEnvLog)}"
    artifact_dir="${toPosix(join(ws.dir, 'target'))}/wasm32-unknown-unknown/release"
    mkdir -p "$artifact_dir"
    printf '\\0asm\\1\\0\\0\\0' > "$artifact_dir/demo.wasm"
    : > "$artifact_dir/demo.d"
    exit 0
fi
if [[ "\${1:-}" == "run" ]]; then
    printf '%s\\n' "$*" >> "${toPosix(splitLog)}"
    printf 'RUSTFLAGS=%s\\n' "\${RUSTFLAGS:-}" >> "${toPosix(splitEnvLog)}"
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
            if (k.startsWith('CARGO_PROFILE_RELEASE_') || k === 'RUSTFLAGS') delete cleanEnv[k];
        }

        const jsonOut = execFileSync(
            'bash',
            [SCRIPT, 'demo', '--split', '--opt-by', 'brotli', '--report-json', '--out', ws.out],
            { cwd: ws.dir, env: cleanEnv, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
        );

        // 1. Cargo received --size preset + --cfg rune_wasm_split + -C link-arg=--emit-relocs
        const cargoEnv = readFileSync(cargoEnvLog, 'utf8');
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_OPT_LEVEL=z/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_LTO=fat/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1/);
        assert.match(cargoEnv, /CARGO_PROFILE_RELEASE_PANIC=abort/);
        assert.match(cargoEnv, /RUSTFLAGS=.*--cfg rune_wasm_split/);
        assert.match(cargoEnv, /RUSTFLAGS=.*-C link-arg=--emit-relocs/);
        assert.match(cargoEnv, /RUSTFLAGS=.*-C link-arg=--no-merge-data-segments/);

        // 2. rune split invoked twice (pre-opt then --finalize-manifest) and did NOT inherit wasm-only RUSTFLAGS
        const splitCalls = readFileSync(splitLog, 'utf8').trim().split(/\r?\n/);
        assert.equal(splitCalls.length, 2);
        assert.match(splitCalls[0], /run -p rune-cli -- split .* --out-dir .* --pre-opt/);
        assert.match(splitCalls[1], /run -p rune-cli -- split --finalize-manifest /);
        const splitEnv = readFileSync(splitEnvLog, 'utf8');
        assert.ok(!splitEnv.includes('--cfg rune_wasm_split'), `host rune-cli must not inherit --cfg rune_wasm_split: ${splitEnv}`);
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

        // 6. chunk-loader.js exists and has stamped SPLIT_MANIFEST
        const loaderJs = readFileSync(join(ws.out, 'chunk-loader.js'), 'utf8');
        assert.match(loaderJs, /window\.__runeSplitLoad|SPLIT_LOAD_GLOBAL = '__runeSplitLoad'/);
        assert.ok(!loaderJs.includes('const SPLIT_MANIFEST = null;'), 'SPLIT_MANIFEST must be stamped');
        assert.ok(loaderJs.includes(manifest.chunks[0].file));

        // 7. index.html has <link rel="modulepreload"> strictly for main entry (NO chunks!) and compiles mainModule once
        const html = readFileSync(join(ws.out, 'index.html'), 'utf8');
        assert.match(html, /<link rel="modulepreload" href="\.\/app\.js\?v=[0-9a-f]{16}">/);
        assert.match(html, /<link rel="modulepreload" href="\.\/chunk-loader\.js\?v=[0-9a-f]{16}">/);
        assert.match(html, /<link rel="preload" as="fetch" href="\.\/app_bg\.wasm\?v=[0-9a-f]{16}" crossorigin>/);
        assert.match(html, /compileMain\('\.\/app_bg\.wasm\?v=[0-9a-f]{16}'\)/);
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
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('__rune_main'), ...encodeStr('add_ten'), 0x00, 0,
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
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('__rune_main'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('__rune_main'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('__rune_main'), ...encodeStr('add_ten'), 0x00, 0,
            ...encodeStr('__rune_shared'), ...encodeStr('shared_double'), 0x00, 0,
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
    let failFirstSettings = true;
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

    // 1) Stalled mainReady (before bindMain is ever called) settles with SplitLoadError(TIMEOUT)
    await assert.rejects(
        () => fakeWindow.__runeSplitLoad('settings', { timeoutMs: 40 }),
        (err) => err instanceof SplitLoadError && err.code === 'TIMEOUT',
    );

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
