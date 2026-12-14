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

    // 4. Split feature flags: embedded-sans copies Inter faces, while embedded-mono alone copies none.
    for (const [feature, expectCopies] of [['embedded-sans', true], ['embedded-mono', false]]) {
        const ws = makeStubWorkspace();
        try {
            const vendorPkgDir = join(ws.dir, 'vendor', 'rune-ui-text-0.1.0');
            const webDir = join(vendorPkgDir, 'assets', 'web');
            mkdirSync(webDir, { recursive: true });
            for (const f of faces) {
                writeFileSync(join(webDir, f), `split-${feature}-${f}`);
            }

            const source = 'registry+https://github.com/rust-lang/crates.io-index';
            writeFileSync(
                join(ws.dir, 'Cargo.lock'),
                `[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n\n[[package]]\nname = "rune-ui-text"\nversion = "0.1.0"\nsource = "${source}"\n`,
            );

            const demoId = 'path+file:///demo#0.1.0';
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
                        id: textId,
                        name: 'rune-ui-text',
                        source,
                        manifest_path: join(vendorPkgDir, 'Cargo.toml'),
                        dependencies: [],
                        targets: [{ name: 'rune_ui_text', kind: ['lib'], crate_types: ['lib'] }],
                    },
                ],
                resolve: {
                    nodes: [
                        { id: demoId, features: [], deps: [{ pkg: textId, dep_kinds: [{ kind: null }] }] },
                        { id: textId, features: [feature], deps: [] },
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

            execFileSync('bash', [SCRIPT, 'demo', '--no-default-features', '--features', feature, '--no-html', '--out', ws.out], {
                cwd: ws.dir,
                env: ws.env,
            });
            for (const f of faces) {
                if (expectCopies) {
                    assert.equal(readFileSync(join(ws.out, f), 'utf8'), `split-${feature}-${f}`, feature);
                } else {
                    assert.equal(existsSync(join(ws.out, f)), false, `${feature} must not copy ${f}`);
                }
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

test('Python unit test suite scripts/web_build_snippets_tests.py passes', () => {
    const python = process.env.PYTHON || 'python3';
    const pyTests = resolve(fileURLToPath(new URL('./web_build_snippets_tests.py', import.meta.url)));
    execFileSync(python, ['-m', 'unittest', '-v', pyTests], { stdio: 'pipe' });
});
