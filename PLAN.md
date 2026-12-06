# Rune: plan

*For how Rune works in code today, see [`ARCHITECTURE.md`](ARCHITECTURE.md). Research notes behind
specific decisions live in [`research/`](research/). Items marked **Target** describe planned
direction not yet built.*

## The short version

Rune is a Rust GPU UI framework with its own renderer, text pipeline, layout store, state model,
analytic springs, and native platform bridges, built for 120 Hz feel across macOS, Windows, Linux,
web, iOS, and Android—and designed from day one to be written and verified headlessly by coding
agents.

**Direction:** Rune apps carry their own token-driven design language on every platform rather than
imitating per-OS controls, while keeping behaviour native (IME, accessibility, windowing,
clipboard, scroll momentum). Rune itself ships no brand: `themes/opencode` and `rune-kit` are the
reference theme and component library, proven by recreating OpenCode Desktop natively across all
three desktops.

| Layer | Current implementation & direction | Instead of |
|---|---|---|
| Language | Rust (2024), thin `objc2`/JNI/Swift host shims where an OS API requires them | Zig, C++, Swift-only |
| GPU | Native Apple Metal backend (`metal-backend`, `objc2-metal` via `wgpu::custom`) by default on macOS; `wgpu` on Windows, Linux, web, Android, and by default on iOS | Hand-written Vulkan/D3D12 |
| Renderer | Single instanced 128-byte uber-quad SDF pass + R8 glyph atlas + GPU outline text (`Windfoil`, `Slug`, `Lcd`); inline soft-edge clips; `vello_gpu` sparse strips for complex vector art remain **Target** | Compute Vello, Skia |
| Look | Brand-free semantic token core + `rune-kit` + external theme crates (`themes/opencode`); optional Apple `NSGlassEffectView` / Windows Mica / Wayland blur underlays | Framework-baked brand |
| Text | Parley + HarfRust + skrifa + fontique with two-tier shape/rewrap cache; `FontSmoothing::On` (CoreGraphics pipeline port) on macOS/Mac web, `WindfoilChromium` elsewhere | CoreText-only, cosmic-text |
| Text editing / IME | **Built:** `TextEdit` (`rune-edit`: rich marks, blocks, pills, multi-caret, undo) + native IME bridges (macOS, Windows, Wayland, iOS `UITextInput` with native selection handles and edit menu, Android `InputConnection`, web `<textarea>`). **Target:** rope/`sum_tree` backing, iOS magnifying loupe UI, and Apple Intelligence Writing Tools | Unpatched `winit` IME, hidden native fields |
| Layout | Taffy (flex, grid, block) over `rune-taffy::LayoutStore` plus `virtual_rows` virtualization | Custom flexbox solver, SwiftUI proposals |
| State | Plain Rust `S`, keyed retained `El` tree, queued `&mut S` handlers, `Live<T>` bindings, explicit `rune::machine` state machines | Signals, `Rc<RefCell>` entities, immediate mode |
| Animation | Analytic spring tracks (`Spring::new(duration, bounce)`) sampled on the main thread today (`ARCHITECTURE.md`); dedicated display-link render thread over a command channel is **Target** | Animating by re-running views |
| Accessibility | AccessKit (NSAccessibility, UI Automation, AT-SPI, Android TalkBack via `accesskit_android`, iOS VoiceOver / Switch Control / Voice Control via `UIAccessibilityElement`) + web DOM mirror, shared with headless agent `--tree` inspection | Custom per-OS a11y trees |
| Shells | Vendored `winit` + native per-platform bridges (`platform/macos`, `win32`, `wayland`/`layer_shell`, `ios` UIKit / `ios/RuneView`, `android`, `LayerHost` for Apple `CAMetalLayer` and Android `ANativeWindow`, web `<canvas>`) | Unpatched `winit` alone, SDL3 |
| Hot reload | **Built:** `rune dev` / `hot` feature via `subsecond::HotFn` on desktop, plus `rune-psychoscript`. **Target:** ≤ 100 ms live token/literal reload without recompile and iPhone split-process dev mode | View DSL interpreters |

---

## 1. Why build this

Small high-craft desktop and mobile surfaces repeatedly hit architectural ceilings in existing Rust
UI stacks ([01](research/01-gpui-zed-warp.md), [02](research/02-rust-ui-ecosystem.md)):

1. **Compositing and glass:** single-pass renderers lacked isolated group opacity, in-app pyramid
   backdrop blur, and transaction-synced native glass underlays.
2. **Main-thread animation stalls:** re-running app views per animation tick couples 120 Hz motion
   to application work and risks re-entrant entity borrow panics.
3. **Overlay and launcher shells:** HUDs, non-activating panels, system trays, and layer-shell
   surfaces need first-class focus, Spaces, and hit-shape control without per-frame window resizes.
4. **Typography:** thin uncalibrated grayscale glyphs and uncached reshaping miss the bar set by
   CoreText and Chromium.

**Decision:** build a clean retained stack over foundational crates (Taffy, Parley, AccessKit,
`wgpu` + native Metal) with spring tracks and headless verification built into the core.

## 2. Tenets

1. **Feel is the product.** 120 Hz, velocity-preserving spring retargeting, two-edge pixel snapping
   on stationary edges, soft-edge clips, and zero first-frame or Reduced Motion pops.
2. **Animation never runs through view code.** Views declare target styles and structure on
   commits; retained tracks advance motion between commits.
3. **Everything observable.** Layout rects, styles, accessibility nodes, springs, and frame traces
   are queryable headlessly on a virtual clock.
4. **One way to do things.** Plain Rust functions returning `El`, explicit keys, no view macros.
5. **Native behaviour, unified look.** IME, accessibility, clipboard, menus, trays, and scroll
   momentum follow the host OS; visual tokens come from the app's theme.
6. **Owned, not wrapped.** Depend on focused engines (Taffy, Parley, AccessKit), never on another
   UI framework.
7. **Engineered for agent velocity and verification:**
   - **Fast path + reference oracle:** scalar CPU reference rendering (`crates/rune-ref`) and
     CoreText/Storybook diffs validate GPU shaders and text pipelines ([24](research/24-reference-renderer.md)).
   - **Data-oriented runtime:** flat arenas, `#[repr(C)]` type-erased `RuntimeCore`, zero steady
     frame allocations enforced by counting-allocator tests, and precompiled shaders.
   - **Explicit state machines:** modal and timed logic uses `rune::machine` enums and pure `step`
     functions fenced by `Attempt` tokens.

## 3. Architecture

```text
                 ┌──────────────────────── dev only: same protocol over USB/Wi-Fi ────────────────────────┐
                 │                                                                                        │
┌────────────────┴─────────────────────────────┐      commands: tree diff,       ┌────────────────────────┴───────────────────────┐
│ APP SIDE  (platform main thread by default)  │      layout rects, targets,     │ RENDER THREAD  (Target; main thread today)     │
│                                              │      springs, text runs         │                                                │
│  plain state S + explicit state machines     │ ──────────────────────────────▶ │  presented tree + analytic spring tracks       │
│  view fns  →  keyed El tree  →  flatten      │                                 │  presence (exiting nodes), layout edge tracks  │
│  Taffy layout at the target state            │ ◀────────────────────────────── │  scroll physics, Live<T> 1:1 bindings          │
│  Parley shaping + two-tier shape/wrap cache  │      events: hits, gestures,    │  paint walk → 128-byte Instance buffers        │
│  queued handlers (&mut S), AccessKit updates │      settles, presented ids     │  encode (native Metal / wgpu) → present        │
└──────────────┬───────────────────────────────┘                                 └──────────────┬─────────────────────────────────┘
               │ platform calls                                                                 │ CATransaction / DirectComposition
┌──────────────┴───────────────────────────────┐                                 ┌──────────────┴─────────────────────────────────┐
│ SHELL (vendored winit + native bridges)      │                                 │ NATIVE LAYERS & SURFACES                       │
│  windows/panels, menus, trays, clipboard,    │                                 │  NSGlassEffectView / Mica / Wayland blur,      │
│  IME bridges, AccessKit, lifecycle           │                                 │  IOSurface / D3D / dmabuf zero-copy video      │
└──────────────────────────────────────────────┘                                 └────────────────────────────────────────────────┘
```

Today commit, layout, motion sampling, paint, and GPU submission run on one UI thread while tasks,
`Latest<T>`, image decoding, media pipelines, and GPU prewarming run on background pools (see
[`ARCHITECTURE.md`](ARCHITECTURE.md)). Splitting the presented tree onto a dedicated display-link
render thread over a serializable command channel remains **Target** ([06](research/06-reactivity-animation.md)):

- **Animations survive a busy app thread** with zero view, layout, or diff work per frame.
- **iPhone split-process dev mode** can tunnel the same command stream over USB while hot-patching
  Rust on the Mac (§5).
- **Deterministic replay** can record and replay the command stream directly (§6).

## 4. Core layers

- **4.1 Language:** Rust 2024 with `#![forbid(unsafe_code)]` in pure-Rust crates and isolated FFI
  leaf modules ([04](research/04-language-gpu-renderer.md)).
- **4.2 GPU:** `crates/rune-gpu` runs Rune's native `objc2-metal` backend (`metal-backend`) via
  `wgpu::custom` by default on macOS ([34](research/34-own-gpu-plan.md)), and `wgpu` on Windows
  (D3D12 + WARP fallback), Linux (Vulkan), web (WebGPU + optional WebGL2), Android, and iOS.
  Built-in shaders precompile to `.metallib` on Apple and DXBC on Windows.
- **4.3 Renderer:** one 128-byte uber-quad pipeline (`Classic`, `Windfoil`, `Lcd`) plus passes for
  isolated layers, dual-filter backdrop blur, custom `Compositor` effects (`rune-fx`,
  `rune-light`), and zero-copy `NativeSurface` video. Opt-in Display P3 / extended-linear wide-color
  output is built on macOS (`App::wide_color`, `WindowSpec::wide_color`,
  `ConfiguredOverlay::wide_color`, `Color::p3`, `ColorGamut::DisplayP3` on `Rgba16Float`
  `EXTENDED_SRGB_LINEAR`); wide-color swapchains on other platforms and `vello_gpu` sparse strips
  remain **Target**.
- **4.4 Native backdrop sync:** `El::system_material` syncs macOS `NSGlassEffectView` /
  `NSVisualEffectView` frames in the drawable's `CATransaction` ([26](research/26-system-material-sync.md)),
  alongside Windows 11 Mica/Acrylic and Wayland blur.
- **4.5 Text:** Parley + HarfRust + skrifa + fontique ([05](research/05-text-ime-a11y-layout.md),
  [23](research/23-text-quality.md), [28](research/28-resize-rewrap.md), [32](research/32-engine-plan.md)).
  Scale-animating text renders straight from GPU outlines in Windfoil/Slug modes.
- **4.6 Text editing & IME:** `crates/rune-edit` (`TextEdit`) owns rich inline `Mark`s, atomic
  `Mark::Pill` objects, paragraph blocks, multi-caret, bounded undo, and HTML clipboard support,
  paired with native IME bridges on macOS, Windows, Wayland, iOS (`UITextInput` with autocorrect,
  predictive bar, dictation, floating cursor, shake/three-finger undo, native selection handles, and
  `UIEditMenuInteraction` / `UIMenuController` edit menu), Android, and web. Rope/`sum_tree` storage
  for multi-megabyte files ([27](research/27-long-note-editing.md)), a rendered iOS magnifying loupe
  view (the focal point is already tracked in `FieldTouchState`), and Apple Intelligence Writing
  Tools / `UITextInteraction` ([03](research/03-flutter-apple-rive-figma.md)) remain **Target**.
- **4.7 Layout:** Taffy over `rune-taffy::LayoutStore` ([32](research/32-engine-plan.md),
  [37](research/37-what-to-own-next.md)), `El::virtual_rows`, and `rune::memo` subtree reuse
  ([38](research/38-view-rerun-and-commit-cost.md)).
- **4.8 State:** app state is a plain Rust struct `S` owned by `Runtime<S>`:

```rust
fn pill(s: &Recorder, _: &mut Cx<Recorder>) -> El {
    row().key("pill").gap(8.0).radius(999.0).motion(motion::SNAPPY)
        .child_if(s.recording, || el().key("dot").size(8.0, 8.0).radius(4.0).fill(s.record_ink))
        .child(text(&s.elapsed).key("time"))
        .on_press(|s: &mut Recorder| s.stop())
}
```

- **4.9 Animation:** `Spring::new(duration, bounce)` matches SwiftUI's parameterisation; tracks
  store analytic segments so retargets keep exact `(x, v)` at the frame's presentation timestamp
  ([15](research/15-research-motion-perception.md)); layout animates per edge; exiting nodes remain
  mounted until opacity reaches 0.

## 5. Hot reload

- **Built today:** desktop Rust function-body hot-patching via `rune dev` (`crates/rune-cli`) and
  `scripts/rune-dev` (`hot` feature, `subsecond::HotFn` in `crates/rune/src/hot.rs`; ~1 s in the
  minimal [08](research/08-spike-hot-patch.md) spike, ~8 s on larger apps), plus sandboxed
  JavaScript hot reload in `crates/rune-psychoscript`.
- **Target:** ≤ 50 ms live token file reload, ≤ 100 ms AST literal reload without recompiling,
  runtime shader reload, and **split-process iPhone dev mode** (app side hot-patched on Mac,
  driving the iOS `LayerHost` player over USB via the §3 command stream; [07](research/07-hot-reload.md)).

## 6. Agent tooling, guarantees, and verification (§6b, §6c)

- **Built today:** headless `--snap`, `--tree`, `--script`, `--window-script`, `--trace`,
  `--strip`, `--video`, and `--html` on a deterministic virtual clock; `App::playground` story
  galleries; `scripts/motion-audit` smoothness/snap/hitch checks; `crates/rune-ref` CPU reference
  differential tests ([12](research/12-research-rendering.md), [14](research/14-research-determinism-verification.md),
  [24](research/24-reference-renderer.md)); zero-cost idle windows; `CpuFirst` instant desktop/web
  startup ([13](research/13-research-latency-startup.md)); and opt-in GPU spring tracks
  (`crates/rune-gpu/src/springs.rs`, [17](research/17-research-perf-architecture.md)).
- **Target ([09](research/09-agent-native-and-perf-targets.md), [16](research/16-research-agent-generative-ui.md)):**
  live inspector socket over a running window, pixel-to-`file:line` provenance buffer in
  `rune-ref`, deterministic session record/replay files, scene layout/locale fuzzing across window
  sizes and scripts, composited contrast auditing, and reserved-hardware CI frame-budget gates.

## 7. The design language

- **Framework-level theming, zero baked-in brand:** `rune-core` provides `Theme` and OKLab/OKLCH
  colour math; `crates/rune-kit` defines the semantic `Kit` schema (`Palette`, `Elevation`,
  `Type`, `Radius`, `Motion`, `Glyphs`, `Metrics`) and `Kit::neutral`.
- **Reference theme & parity:** `themes/opencode` maps `@opencode/ui`'s light and dark tokens onto
  `Kit`, and `scripts/kit-diff.py` diffs `examples/kit-gallery` scenes against Playwright
  Storybook stories.

## 8. Performance targets

CI currently runs `scripts/file-size.sh` (`file-size.yml`), Linux and Windows MSVC compile checks
(`check.yml`: `rune`, `rune-headless`, and `rune-kit`, plus Linux `--features hot` and Wayland-only
`--no-default-features` checks), workspace Clippy (`clippy.yml`), Android cross-checks and
`android-hello` APK builds (`android.yml`), path-filtered iOS device checks, `ios/RuneView`
`swift test` / `xcodebuild`, and simulator XCFramework / `.app` / `.ipa` builds (`ios.yml`),
scheduled (every 6 hours) and manual test suites on macOS (`macos-tests.yml`) and Linux Mesa
lavapipe / Windows MSVC WARP (`linux-windows-tests.yml`), and `site` / `www` deployments.
Reserved-hardware wall-clock gates remain **Target**:

| Metric | Target |
|---|---|
| Cold process → first presented frame (Mac / iPhone) | Mac p50 ≤ 150 ms (≤ 50 ms pre-rendered), iPhone p95 ≤ 250 ms |
| Input event → presented frame (120 Hz) | p50 ≤ 8.3 ms, p95 ≤ 16.7 ms; CPU dispatch → submit p95 ≤ 4 ms |
| 1,000 spring-animated quads at 120 Hz | CPU p95 ≤ 4 ms, GPU p95 ≤ 4 ms, < 0.1% missed presents |
| 1M-row virtualized list | CPU p95 ≤ 1–2 ms, ≤ 200 realized rows |
| At rest | 0 animation ticks, 0 GPU submissions, ≤ 50 MiB Mac RSS |
| Hot reload (tokens / literals / Rust desktop) | ≤ 50 ms / ≤ 100 ms / ≤ 300 ms goal (~1–8 s built today) |

## 9. Key risks

1. **Mobile text input (`UITextInput`):** custom-rendered mobile text input is where non-native
   stacks most visibly stumble; desktop IME bridges, Android `InputConnection` + selection overlay,
   and iOS `UITextInput` (with autocorrect, predictive bar, dictation, floating cursor,
   shake/three-finger undo, selection handles, and edit menu) are live, while a rendered iOS
   magnifying loupe view and Writing Tools / `UITextInteraction` remain **Target**.
2. **Large single-field documents:** incremental per-paragraph layout (`ParagraphLayout`, reusing
   unchanged prefix/suffix paragraphs and deferring long ASCII pastes beyond 64 lines to budgeted
   per-frame shaping) is live for wrapped, non-truncated multi-paragraph fields, but `TextEdit` is
   still backed by a contiguous `String` (cloned into input elements and undo-group snapshots;
   rope/`sum_tree` remains **Target**) and single-paragraph, unwrapped, or truncated fields still
   stay on `TextLayout::Single` ([27](research/27-long-note-editing.md)).
3. **Cross-platform driver variance:** mitigated by owning native Metal on macOS, `CpuFirst`
   software-adapter fallbacks on Windows/Linux/web, and `rune-ref` differential tests.

## 10. Milestones

| Milestone | Scope | Status |
|---|---|---|
| **M0–M1** Core, theming, gallery, site | `rune` core, Taffy layout, analytic springs, `rune-kit`, `themes/opencode`, headless `--snap`/`--tree`/`--trace`, `site/` and `www/` | **Built** |
| **M2** Desktop settings & shells | Native menus, trays, shortcuts, file dialogs, IME bridges, AccessKit, `metal-backend` on macOS | **Built** |
| **M3** Flagship desktop apps | `rune-kit` app shell, streaming Markdown, 80-language syntax (`rune-highlights`), 17 Mermaid diagrams (`rune-mermaid`), virtualized Tree/Table/DiffView | **Built** |
| **M4** Mac overlays & materials | Non-activating `NSPanel` / Wayland `wlr-layer-shell` / Win32 overlays, `NSGlassEffectView` transaction sync, zero-copy video | **Built** |
| **M5** Web (`wasm32`) | WebGPU + WebGL2 canvas host, DOM a11y mirror, sliding `<textarea>` IME, `CpuFirst`, static `--html` export ([`WEB.md`](WEB.md)) | **Built** |
| **M6** iOS | UIKit shell (`platform/ios`, `ios/RuneView`, [`IOS.md`](IOS.md)), `LayerHost` `CAMetalLayer` embedding, precompiled native-Metal iOS `.metallib`, `UITextInput` + selection handles/edit menu, VoiceOver, clipboard, haptics, and `CADisplayLink.targetTimestamp` pacing built; magnifying loupe UI, Writing Tools, and split-process dev mode **Target** | **In progress** |
| **M7** Android | Native `RuneView` JNI host, touch/IME/clipboard, APK tooling and CI ([`ANDROID.md`](ANDROID.md)) | **Built** |
| **M8** Render thread & inspector | Dedicated render thread over serializable command channel (§3), live inspector socket, rope `TextEdit`, CI perf/fuzz gates | **Target** |
