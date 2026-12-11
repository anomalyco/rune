#![forbid(unsafe_code)]

//! External content-addressed stylesheet and on-demand interactive loader script for
//! static-first story preview bundles.

use std::fmt::Write;

use super::manifest::PreviewTheme;

/// Renders the external content-addressed stylesheet for `index.html`, including pure-CSS
/// radio-button tab selectors so view-mode and viewport switching work with JavaScript disabled.
pub fn render_chrome_css(viewport_count: usize, theme: PreviewTheme) -> String {
    let (bg, surface, surface_alt, border, fg, muted, accent, good, warn, bad) = match theme {
        PreviewTheme::Dark => (
            "#0e1014", "#151820", "#1b202b", "#2a3140", "#eceff4", "#9aa4b5", "#6ea8fe", "#4fd18b",
            "#f0b44c", "#f07178",
        ),
        PreviewTheme::Light => (
            "#f6f7f9", "#ffffff", "#eef1f5", "#d4dae3", "#181d25", "#566070", "#1b64da", "#157f4b",
            "#9b6408", "#c22f3c",
        ),
    };

    // The base sheet writes ~6.4 KB and each viewport ~250 B more; sized once so the buffer
    // never doubles and copies mid-write (a 4 KB start always regrew at least once).
    let mut css = String::with_capacity(6_464 + viewport_count * 272);
    write!(
        css,
        ":root{{--bg:{bg};--sf:{surface};--sf2:{surface_alt};--bd:{border};--fg:{fg};--mu:{muted};--ac:{accent};--ok:{good};--wn:{warn};--er:{bad};--sans:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;--mono:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}}\n\
*{{box-sizing:border-box}}\n\
body{{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 var(--sans)}}\n\
a{{color:var(--ac);text-decoration:none}}a:hover{{text-decoration:underline}}\n\
code,pre,.mono{{font-family:var(--mono);font-size:12px}}\n\
.page{{max-width:1440px;margin:0 auto;padding:20px 24px 48px}}\n\
.hdr{{background:var(--sf);border:1px solid var(--bd);border-radius:10px;padding:18px 20px;margin-bottom:16px}}\n\
.eyebrow{{font:600 11px/1 var(--mono);text-transform:uppercase;letter-spacing:.08em;color:var(--mu);margin:0 0 6px}}\n\
h1{{margin:0 0 10px;font-size:22px;line-height:1.25;word-break:break-word}}\n\
.chips{{display:flex;flex-wrap:wrap;gap:6px}}\n\
.chip{{display:inline-flex;align-items:center;gap:5px;padding:3px 9px;border-radius:999px;background:var(--sf2);border:1px solid var(--bd);font:12px/1.3 var(--mono);color:var(--fg)}}\n\
.chip strong{{color:var(--mu);font-weight:500}}\n\
.chip-ok{{border-color:var(--ok);color:var(--ok)}}\n\
.chip-wn{{border-color:var(--wn);color:var(--wn)}}\n\
.chip-er{{border-color:var(--er);color:var(--er)}}\n\
.notice{{padding:10px 14px;border-radius:8px;border:1px solid var(--bd);background:var(--sf);margin-bottom:14px;font-size:13px;color:var(--mu)}}\n\
.notice-ok{{border-color:var(--ok);color:var(--fg)}}\n\
.notice-wn{{border-color:var(--wn);color:var(--fg)}}\n\
.kpis{{display:grid;grid-template-columns:repeat(auto-fit,minmax(175px,1fr));gap:10px;margin-bottom:16px}}\n\
.kpi{{background:var(--sf);border:1px solid var(--bd);border-radius:8px;padding:11px 14px}}\n\
.kpi-lbl{{font-size:11px;text-transform:uppercase;letter-spacing:.05em;color:var(--mu)}}\n\
.kpi-val{{font:600 17px/1.3 var(--mono);margin-top:2px}}\n\
.kpi-sub{{font-size:11px;color:var(--mu);margin-top:2px}}\n\
.interactive-card{{background:var(--sf);border:1px solid var(--bd);border-radius:10px;padding:14px 18px;margin-bottom:16px}}\n\
.interactive-row{{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px}}\n\
.btn{{appearance:none;border:1px solid var(--ac);background:var(--ac);color:#fff;font:600 13px/1 var(--sans);padding:9px 14px;border-radius:7px;cursor:pointer}}\n\
.btn[disabled]{{opacity:.5;cursor:not-allowed}}\n\
.btn-sec{{background:transparent;color:var(--fg);border-color:var(--bd)}}\n\
.interactive-status{{margin:8px 0 0;font-size:12px;color:var(--mu)}}\n\
.interactive-stage{{margin-top:12px;border:1px solid var(--bd);border-radius:8px;min-height:240px;background:var(--bg);overflow:hidden}}\n\
.interactive-stage canvas{{display:block;width:100%;height:auto}}\n\
.compare-shell{{position:relative}}\n\
.view-radio,.vp-radio{{position:absolute;opacity:0;pointer-events:none;width:1px;height:1px}}\n\
.tab-bars{{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:10px;margin-bottom:14px}}\n\
.tab-group{{display:inline-flex;flex-wrap:wrap;gap:4px;background:var(--sf);border:1px solid var(--bd);border-radius:8px;padding:4px}}\n\
.tab-btn{{display:inline-block;padding:6px 11px;border-radius:6px;font:500 12px/1.2 var(--mono);color:var(--mu);cursor:pointer;user-select:none}}\n\
.tab-btn:hover{{color:var(--fg);background:var(--sf2)}}\n\
#view-side:checked ~ .tab-bars label[for=\"view-side\"],\
#view-head:checked ~ .tab-bars label[for=\"view-head\"],\
#view-base:checked ~ .tab-bars label[for=\"view-base\"],\
#view-diff:checked ~ .tab-bars label[for=\"view-diff\"],\
#vp-all:checked ~ .tab-bars label[for=\"vp-all\"]{{background:var(--ac);color:#fff}}\n\
#view-side:focus-visible ~ .tab-bars label[for=\"view-side\"],\
#view-head:focus-visible ~ .tab-bars label[for=\"view-head\"],\
#view-base:focus-visible ~ .tab-bars label[for=\"view-base\"],\
#view-diff:focus-visible ~ .tab-bars label[for=\"view-diff\"],\
#vp-all:focus-visible ~ .tab-bars label[for=\"vp-all\"]{{outline:2px solid var(--fg);outline-offset:1px}}\n\
#view-head:checked ~ .viewports-wrap .frame-baseline{{display:none}}\n\
#view-head:checked ~ .viewports-wrap .frames-grid{{grid-template-columns:minmax(0,1fr)}}\n\
#view-base:checked ~ .viewports-wrap .frame-head{{display:none}}\n\
#view-base:checked ~ .viewports-wrap .frames-grid{{grid-template-columns:minmax(0,1fr)}}\n\
#view-diff:checked ~ .viewports-wrap{{display:none}}\n\
.vp-panel{{background:var(--sf);border:1px solid var(--bd);border-radius:10px;padding:14px 16px;margin-bottom:16px}}\n\
.vp-head{{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px;margin-bottom:12px}}\n\
.vp-head h2{{margin:0;font-size:15px;font-family:var(--mono)}}\n\
.frames-grid{{display:grid;grid-template-columns:repeat(auto-fit,minmax(320px,1fr));gap:14px;align-items:start}}\n\
.frame-card{{margin:0;border:1px solid var(--bd);border-radius:8px;background:var(--sf2);overflow:hidden}}\n\
.frame-card figcaption{{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:7px 11px;border-bottom:1px solid var(--bd);font:12px/1.2 var(--mono);color:var(--mu)}}\n\
.frame-scroll{{overflow:auto;background:var(--bg);padding:8px}}\n\
.frame-scroll iframe{{display:block;border:1px solid var(--bd);background:#fff;max-width:none}}\n\
.still-img{{display:block;max-width:100%;height:auto;border:1px solid var(--bd);margin-top:8px}}\n\
details.panel{{background:var(--sf);border:1px solid var(--bd);border-radius:10px;margin-bottom:14px;overflow:hidden}}\n\
details.panel > summary{{padding:12px 16px;cursor:pointer;font-weight:600;list-style:none;display:flex;align-items:center;justify-content:space-between;gap:8px;background:var(--sf)}}\n\
details.panel > summary::-webkit-details-marker{{display:none}}\n\
details.panel[open] > summary{{border-bottom:1px solid var(--bd)}}\n\
.panel-body{{padding:12px 16px;overflow-x:auto}}\n\
table{{width:100%;border-collapse:collapse;font-size:12px}}\n\
th,td{{text-align:left;padding:7px 9px;border-bottom:1px solid var(--bd);vertical-align:top}}\n\
th{{color:var(--mu);font:600 11px/1.2 var(--mono);text-transform:uppercase;letter-spacing:.04em;white-space:nowrap}}\n\
td.num,th.num{{text-align:right;font-family:var(--mono);white-space:nowrap}}\n\
.samples{{margin:8px 0 0;padding-left:18px;font-family:var(--mono);font-size:12px}}\n\
.samples li{{margin:2px 0;word-break:break-word}}\n\
.sample-add{{color:var(--ok)}}.sample-rem{{color:var(--er)}}\n\
.note-text{{font-size:12px;color:var(--mu);margin:0 0 10px}}\n\
.ftr{{margin-top:24px;padding-top:12px;border-top:1px solid var(--bd);font-size:12px;color:var(--mu);display:flex;flex-wrap:wrap;justify-content:space-between;gap:8px}}\n"
    )
    .ok();

    for idx in 0..viewport_count {
        write!(
            css,
            "#vp-{idx}:checked ~ .tab-bars label[for=\"vp-{idx}\"]{{background:var(--ac);color:#fff}}\n\
#vp-{idx}:focus-visible ~ .tab-bars label[for=\"vp-{idx}\"]{{outline:2px solid var(--fg);outline-offset:1px}}\n\
#vp-{idx}:checked ~ .viewports-wrap .vp-panel:not(.vp-panel-{idx}){{display:none}}\n"
        )
        .ok();
    }
    css
}

/// Renders the deterministic, zero-dependency loader script referenced only when an optional
/// standalone interactive story WASM bundle is attached.
///
/// The script never fetches WASM automatically on page load. It validates nested relative asset
/// paths under `assets/`, probes `file:` origin safety, `WebAssembly`, optional JSPI
/// (`WebAssembly.Suspending` and `WebAssembly.promising`), and WebGPU/WebGL2 availability, and
/// imports the story module strictly when the reviewer clicks `"Try interactive"`.
pub fn render_interactive_loader_js() -> String {
    r#"(function () {
  "use strict";
  var SAFE_ASSET = /^assets\/[a-z0-9][a-z0-9._-]*(?:\/[A-Za-z0-9][A-Za-z0-9._-]*){0,11}$/;

  function isSafeAsset(path) {
    if (typeof path !== "string" || path.length > 256 || !SAFE_ASSET.test(path)) {
      return false;
    }
    if (path.indexOf("..") !== -1 || path.indexOf("\\") !== -1) {
      return false;
    }
    var parts = path.slice("assets/".length).split("/");
    for (var i = 0; i < parts.length; i++) {
      var seg = parts[i];
      if (!seg || seg.length > 128 || seg.charAt(0) === "." || seg.charAt(seg.length - 1) === ".") {
        return false;
      }
    }
    return true;
  }

  function setStatus(root, statusEl, state, message) {
    root.setAttribute("data-state", state);
    if (statusEl) {
      statusEl.textContent = message;
    }
  }

  function probeCapabilities(cfg) {
    if (window.location && window.location.protocol === "file:") {
      return {
        ok: false,
        state: "file-origin-blocked",
        message: "Interactive mode is unavailable over file:// because browsers block ES module and WASM fetches. Serve this preview folder over local HTTP (for example: python3 -m http.server); the static before/after comparison and recorded action trace remain active."
      };
    }
    if (typeof WebAssembly !== "object" || WebAssembly === null) {
      return {
        ok: false,
        state: "no-webassembly",
        message: "WebAssembly is unavailable in this browser. Retaining the static before/after comparison and recorded action trace."
      };
    }
    if (cfg.requiresJspi) {
      var hasSuspending = typeof WebAssembly.Suspending === "function";
      var hasPromising = typeof WebAssembly.promising === "function";
      if (!hasSuspending || !hasPromising) {
        return {
          ok: false,
          state: "missing-jspi",
          message: "Interactive story requires WebAssembly JSPI (WebAssembly.Suspending and WebAssembly.promising; Chrome/Edge 137+, Firefox 153+, Safari/iOS 27+). Retaining the static before/after comparison and recorded action trace."
        };
      }
    }
    var hasWebGpu = typeof navigator === "object" && navigator !== null && "gpu" in navigator;
    var hasWebGl2 = typeof WebGL2RenderingContext === "function";
    var hasGraphics = cfg.requiresWebGpu
      ? (hasWebGpu || (cfg.supportsWebGl2 && hasWebGl2))
      : (hasWebGpu || hasWebGl2);
    if (!hasGraphics) {
      return {
        ok: false,
        state: "missing-graphics-backend",
        message: "Neither WebGPU nor an enabled WebGL2 fallback was detected in this browser. Retaining the static before/after comparison and recorded action trace."
      };
    }
    return {
      ok: true,
      state: "ready",
      message: "Browser capability check passed. Nothing is downloaded until you click Try interactive."
    };
  }

  function init() {
    var root = document.getElementById("rune-interactive");
    if (!root) return;
    var tryBtn = document.getElementById("rune-try-interactive");
    var backBtn = document.getElementById("rune-back-static");
    var statusEl = document.getElementById("rune-interactive-status");
    var mountId = root.getAttribute("data-mount-id") || "rune-interactive-stage";
    var stage = document.getElementById(mountId);
    var entry = root.getAttribute("data-entry") || "";
    var wasm = root.getAttribute("data-wasm") || "";

    if (!isSafeAsset(entry) || !isSafeAsset(wasm)) {
      if (tryBtn) tryBtn.disabled = true;
      setStatus(root, statusEl, "invalid-asset", "Rejected unsafe interactive asset reference. Static comparison remains active.");
      return;
    }

    var cfg = {
      entry: entry,
      wasm: wasm,
      story: root.getAttribute("data-story") || "",
      seed: root.getAttribute("data-seed") || "0",
      clock: root.getAttribute("data-clock") || "",
      requiresJspi: root.getAttribute("data-requires-jspi") === "true",
      requiresWebGpu: root.getAttribute("data-requires-webgpu") === "true",
      supportsWebGl2: root.getAttribute("data-supports-webgl2") === "true"
    };

    var probe = probeCapabilities(cfg);
    if (!probe.ok) {
      if (tryBtn) tryBtn.disabled = true;
      setStatus(root, statusEl, probe.state, probe.message);
      return;
    }

    if (tryBtn) tryBtn.disabled = false;
    setStatus(root, statusEl, probe.state, probe.message);

    var active = false;
    var loading = false;
    var attempt = 0;
    var presentHandler = null;

    function detachPresentListener() {
      if (stage && presentHandler) {
        stage.removeEventListener("runepresent", presentHandler);
        presentHandler = null;
      }
    }

    function restoreStatic(state, message) {
      attempt += 1;
      active = false;
      loading = false;
      detachPresentListener();
      if (stage) {
        stage.hidden = true;
        stage.replaceChildren();
      }
      if (backBtn) backBtn.hidden = true;
      if (tryBtn) tryBtn.disabled = false;
      setStatus(root, statusEl, state, message);
    }

    if (backBtn) {
      backBtn.addEventListener("click", function () {
        restoreStatic("ready", "Returned to static comparison view.");
      });
    }

    if (tryBtn) {
      tryBtn.addEventListener("click", function () {
        if (active || loading) return;
        attempt += 1;
        var myAttempt = attempt;
        loading = true;
        var sawPresent = false;
        tryBtn.disabled = true;
        if (backBtn) backBtn.hidden = false;
        setStatus(root, statusEl, "loading", "Loading standalone interactive story artifact on demand...");

        var startedAt = typeof performance === "object" && performance.now ? performance.now() : 0;
        var entryUrl = new URL("./" + cfg.entry, document.baseURI).href;
        var wasmUrl = new URL("./" + cfg.wasm, document.baseURI).href;

        detachPresentListener();
        if (stage) {
          stage.replaceChildren();
          var canvas = document.createElement("canvas");
          canvas.id = mountId + "-canvas";
          canvas.setAttribute("aria-label", "Interactive preview canvas for " + cfg.story);
          stage.appendChild(canvas);
          stage.hidden = false;
          presentHandler = function () {
            if (myAttempt !== attempt || !active) return;
            sawPresent = true;
            detachPresentListener();
            var elapsed = startedAt ? Math.round(performance.now() - startedAt) : 0;
            setStatus(root, statusEl, "active", "Interactive story presented (" + elapsed + " ms). Click Back to static to restore the comparison.");
          };
          stage.addEventListener("runepresent", presentHandler);
        }

        import(entryUrl)
          .then(function (mod) {
            if (myAttempt !== attempt) return null;
            if (mod && typeof mod.default === "function") {
              return Promise.resolve(mod.default({ module_or_path: wasmUrl })).then(function () { return mod; });
            }
            return mod;
          })
          .then(function (mod) {
            if (myAttempt !== attempt) return null;
            // Mark active before invoking start so a synchronous `runepresent` event is preserved.
            active = true;
            if (mod && typeof mod.start_story === "function") {
              return Promise.resolve(mod.start_story({ story: cfg.story, seed: cfg.seed, clock: cfg.clock, mountId: mountId }));
            }
            if (mod && typeof mod.start === "function") {
              return Promise.resolve(mod.start());
            }
            return undefined;
          })
          .then(function () {
            if (myAttempt !== attempt) return;
            loading = false;
            if (!sawPresent) {
              var elapsed = startedAt ? Math.round(performance.now() - startedAt) : 0;
              setStatus(root, statusEl, "active", "Interactive story active (initialized in " + elapsed + " ms). Click Back to static to restore the comparison.");
            }
          })
          .catch(function (err) {
            if (myAttempt !== attempt) return;
            var reason = err && err.message ? String(err.message) : String(err);
            restoreStatic("load-failed", "Interactive story failed to load (" + reason + "). Static before/after comparison remains active.");
          });
      });
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
"#
    .to_owned()
}
