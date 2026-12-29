//! Constructs a boxed [`Runtime`] from an [`AppSpec`] and optional [`RuntimeConfig`].

use crate::runtime::{Env, Runtime, RuntimeCore, Waker};
use crate::text::TextSystem;

use super::{AppSpec, RuntimeConfig};

/// Seeds `ImageCache`'s process-wide default SVG text font set once from app-bundled font bytes
/// when no SVG font set has been registered yet, skipping unsupported or malformed faces, and
/// installs a lazy system-font fallback resolver for missing glyphs (such as CJK) on native hosts.
#[inline]
pub(crate) fn seed_default_svg_fonts(fonts: &[&'static [u8]], families: (&str, &str)) {
    #[cfg(feature = "svg-text")]
    {
        if !fonts.is_empty() {
            let _seeded = crate::ImageCache::seed_default_svg_fonts_if_unset(fonts, families.0);
        }
        #[cfg(all(feature = "text-full", not(target_arch = "wasm32")))]
        install_svg_font_fallback();
    }
    #[cfg(not(feature = "svg-text"))]
    let _ = (fonts, families);
}

#[cfg(all(feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
fn install_svg_font_fallback() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let _ = crate::ImageCache::set_seeded_svg_font_fallback_if_unset(std::sync::Arc::new(
            resolve_svg_font_fallback,
        ));
    });
}

/// Resolves outline-bearing system font blobs lazily for SVG `<text>` characters missing from the
/// app's seeded font set, reusing `rune-text`'s platform fallback and shared `mmap` blob cache.
#[cfg(all(feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
#[cold]
#[inline(never)]
pub(crate) fn resolve_svg_font_fallback(
    chars: &[char],
    family_list: &str,
) -> Vec<rune_image::SvgSharedFontBytes> {
    use std::path::PathBuf;

    use crate::text::fonts::{language, system_fonts};

    const MAX_NAMED_FAMILIES: usize = 8;
    const MAX_FALLBACK_PATHS: usize = 16;

    if chars.is_empty() || !system_fonts::system_fonts_enabled() {
        return Vec::new();
    }

    let mut paths: Vec<PathBuf> = Vec::new();
    let push_unique = |dst: &mut Vec<PathBuf>, src: Vec<PathBuf>| {
        for path in src {
            if dst.len() >= MAX_FALLBACK_PATHS {
                break;
            }
            if !dst.contains(&path) {
                dst.push(path);
            }
        }
    };

    // Prefer installed families explicitly named in the SVG's `font-family` list when they map at
    // least one missing character.
    let mut checked_names = 0usize;
    for raw in family_list.split(',') {
        if checked_names >= MAX_NAMED_FAMILIES || paths.len() >= MAX_FALLBACK_PATHS {
            break;
        }
        let name = raw.trim().trim_matches('"').trim_matches('\'').trim();
        if name.is_empty() || is_generic_css_family(name) {
            continue;
        }
        checked_names += 1;
        if system_fonts::family_coverage(name, chars).is_some_and(|n| n > 0) {
            push_unique(&mut paths, system_fonts::installed_family_files(name));
        }
    }

    let locale = language::chosen_tag();
    if paths.len() < MAX_FALLBACK_PATHS {
        push_unique(
            &mut paths,
            system_fonts::fallback_family_files(chars, locale.as_deref()),
        );
    }

    let mut out: Vec<rune_image::SvgSharedFontBytes> = Vec::new();
    #[cfg(target_vendor = "apple")]
    let mut saw_non_outline = false;
    for path in &paths {
        let Some(blob) = system_fonts::blobs::load_blob(path) else {
            continue;
        };
        if has_standard_sfnt_outlines(blob.data()) {
            out.push(blob.into_raw_parts().0);
        } else {
            #[cfg(target_vendor = "apple")]
            {
                saw_non_outline = true;
            }
        }
    }

    // On macOS 15+ / iOS 18+, CoreText's default Chinese fallback (PingFang) can expose `hvgl`-only
    // outlines that `rune-svg`'s pure-Rust SFNT outliner cannot read; try standard-outline CJK
    // stand-in families when needed.
    #[cfg(target_vendor = "apple")]
    if (out.is_empty() || saw_non_outline) && chars.iter().copied().any(system_fonts::is_cjk) {
        let traditional = ["TC", "HK", "MO"].iter().any(|tag| family_list.contains(tag))
            || locale
                .as_deref()
                .is_some_and(|l| ["Hant", "TW", "HK", "MO"].iter().any(|tag| l.contains(tag)));
        let candidates: &[&str] = if traditional {
            &["Heiti TC", "Heiti SC", "Hiragino Sans GB", "STHeiti", "Songti TC", "Hiragino Sans"]
        } else {
            &["Hiragino Sans GB", "Heiti SC", "Heiti TC", "STHeiti", "Songti SC", "Hiragino Sans"]
        };
        for &candidate in candidates {
            let mut added = false;
            for path in system_fonts::installed_family_files(candidate) {
                if paths.contains(&path) {
                    continue;
                }
                if let Some(blob) = system_fonts::blobs::load_blob(&path)
                    && has_standard_sfnt_outlines(blob.data())
                {
                    paths.push(path);
                    out.push(blob.into_raw_parts().0);
                    added = true;
                }
            }
            if added {
                break;
            }
        }
    }

    out
}

#[cfg(all(feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
fn is_generic_css_family(name: &str) -> bool {
    name.eq_ignore_ascii_case("serif")
        || name.eq_ignore_ascii_case("sans-serif")
        || name.eq_ignore_ascii_case("monospace")
        || name.eq_ignore_ascii_case("cursive")
        || name.eq_ignore_ascii_case("fantasy")
        || name.eq_ignore_ascii_case("system-ui")
        || name.eq_ignore_ascii_case("ui-sans-serif")
        || name.eq_ignore_ascii_case("ui-serif")
        || name.eq_ignore_ascii_case("ui-monospace")
        || name.eq_ignore_ascii_case("ui-rounded")
}

/// Returns `true` when an SFNT or TTC blob contains at least one face with `glyf`, `CFF `, or
/// `CFF2` outlines readable by `rune-svg` (skipping `hvgl`-only and bitmap-only fonts).
#[cfg(all(feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
pub(crate) fn has_standard_sfnt_outlines(data: &[u8]) -> bool {
    let read_u32 = |off: usize| -> Option<u32> {
        let bytes: [u8; 4] = data.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    };
    if data.get(0..4) == Some(b"ttcf") {
        let Some(num) = read_u32(8) else {
            return false;
        };
        let count = (num as usize).min(64);
        return (0..count).any(|i| {
            read_u32(12 + i * 4).is_some_and(|off| sfnt_face_has_outlines(data, off as usize))
        });
    }
    sfnt_face_has_outlines(data, 0)
}

#[cfg(all(feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
fn sfnt_face_has_outlines(data: &[u8], base: usize) -> bool {
    let Some(ver) = base.checked_add(4).and_then(|end| data.get(base..end)) else {
        return false;
    };
    if !matches!(ver, b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
        return false;
    }
    let Some(nt) = base.checked_add(6).and_then(|end| data.get(base + 4..end)) else {
        return false;
    };
    let count = usize::from(u16::from_be_bytes([nt[0], nt[1]]));
    let Some(dir) = base.checked_add(12) else {
        return false;
    };
    let Some(dir_end) = count.checked_mul(16).and_then(|n| dir.checked_add(n)) else {
        return false;
    };
    let Some(records) = data.get(dir..dir_end) else {
        return false;
    };
    records
        .chunks_exact(16)
        .any(|rec| matches!(&rec[0..4], b"glyf" | b"CFF " | b"CFF2"))
}

#[inline(never)]
fn init_text_system(fonts: &[&'static [u8]], families: (&'static str, &'static str)) -> TextSystem {
    crate::marks::mark("text.begin");
    let text = TextSystem::for_window(fonts, families);
    seed_default_svg_fonts(fonts, families);
    crate::marks::mark("text.fonts");
    text
}

#[inline(never)]
fn configure_runtime_core(core: &mut RuntimeCore, title: &str, waker: Waker) {
    core.enable_motion_needs_cause();
    core.host.window_title.start(title);
    // The capture presets (`RUNE_CONTRAST`, `RUNE_INCREASE_CONTRAST`,
    // `RUNE_REDUCE_TRANSPARENCY`, `RUNE_TEXT_SCALE`), never the machine's own settings, so a
    // headless snap shows an app in a contrast theme, under Increase Contrast / Reduce
    // Transparency, or at a scaled system text size.
    core.set_system_contrast(crate::platform::preferences::contrast_preset());
    core.set_system_increased_contrast(crate::platform::preferences::increased_contrast_preset());
    core.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency_preset());
    if let Some(text_scale) = crate::platform::text_scale::preset() {
        core.set_system_text_scale(text_scale);
    }
    #[cfg(feature = "hot")]
    {
        core.set_live_waker(waker.clone());
        if super::tooling_hooks::hot_enabled() {
            super::tooling_hooks::connect_hot_session(core, waker);
        }
    }
    #[cfg(not(feature = "hot"))]
    core.set_live_waker(waker);
}

#[inline(never)]
fn run_setup_scoped(
    run: &mut dyn FnMut(),
) -> (crate::SceneSetup, Vec<Box<dyn std::any::Any>>) {
    crate::marks::mark("app.setup");
    let ((), setup, scene_windows) = crate::with_scene_setup_windows(run);
    (setup, scene_windows)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn runtime_for<S: 'static>(
    spec: &AppSpec<S>,
    state: S,
    size: (f32, f32),
    env: Env,
    waker: Waker,
) -> Runtime<S> {
    *runtime_for_configured(spec, Box::new(state), size, env, waker, None)
}

/// The state comes in boxed and the runtime goes out boxed: an unoptimised build gives every move
/// of a value its own stack slot, so moving an app's state and its runtime by value through the
/// launch made the debug frames grow with the state's size (a large state overflowed Windows' 1 MB
/// main-thread stack).
#[doc(hidden)] pub fn runtime_for_configured<S: 'static>(
    spec: &AppSpec<S>,
    state: Box<S>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    config: Option<RuntimeConfig<S>>,
) -> Box<Runtime<S>> {
    let text = init_text_system(spec.fonts, spec.families);
    let mut rt = Runtime::boxed(state, spec.view, size, env, text);
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    configure_runtime_core(rt.core_mut(), &spec.title, waker.clone());
    // Apply App-level runtime settings (including `emoji_family` and `font_smoothing`) before
    // `setup` runs so measurements in `setup` use the window's configured `TextSystem` and keep
    // their shaped layouts warm into the first frame.
    if let Some(config) = config {
        rt.configure(config);
    }
    if let Some(f) = spec.setup {
        #[cfg(feature = "hot")]
        {
            rt.hooks.setup = Some((f, waker.clone()));
        }
        let mut waker_slot = Some(waker);
        let (setup, scene_windows) = run_setup_scoped(&mut || {
            let Some(waker) = waker_slot.take() else { return };
            rt.in_turn_scope(|rt| {
                crate::text::lend(&mut rt.text, || {
                    #[cfg(feature = "hot")]
                    if super::tooling_hooks::hot_enabled() {
                        super::tooling_hooks::patched_or_original!("setup", f, &mut rt.state, waker);
                        return;
                    }
                    f(&mut rt.state, waker);
                })
            })
        });
        rt.core_mut().frame.merge_scene_setup(setup);
        #[cfg(not(target_arch = "wasm32"))]
        for spec in crate::downcast_scene_windows::<S>(scene_windows) {
            let handle = crate::WindowHandle::new(&spec.key);
            rt.core_mut()
                .host
                .pending_shared_windows
                .push(crate::window::spec::new_shared_window_request(spec, handle));
        }
        #[cfg(target_arch = "wasm32")]
        drop(scene_windows);
        crate::marks::mark("app.setup.done");
    }
    rt
}

#[cfg(all(test, feature = "svg-text", feature = "text-full", not(target_arch = "wasm32")))]
#[path = "runtime_init_tests.rs"]
mod tests;
