//! `frame-profile` counters and environment switches: forced pinned pipelines
//! (`RUNE_PINNED`) and the glyph-pack summary (`RUNE_GLYPH_PACK_STATS`).

use crate::GlyphPackStats;

#[doc(hidden)]
pub fn pinned_forced() -> Option<bool> {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| match rune_core::env::var("RUNE_PINNED").as_deref() {
        Some("all") => Some(true),
        Some("off") => Some(false),
        _ => None,
    })
}

pub(crate) static PINNED_DRAWN: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn pinned_env_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_PINNED").is_some())
}

pub(crate) fn glyph_pack_env_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_GLYPH_PACK_STATS").is_some())
}

static GLYPH_PACK_REPORT: std::sync::Mutex<GlyphPackStats> =
    std::sync::Mutex::new(GlyphPackStats::new());

pub(crate) fn record_glyph_pack_report(stats: &GlyphPackStats) {
    if glyph_pack_env_enabled()
        && let Ok(mut guard) = GLYPH_PACK_REPORT.lock()
    {
        guard.merge(stats);
    }
}

#[doc(hidden)]
pub fn report_pinned() {
    static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let frame = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pinned_env = pinned_env_enabled();
    let pack_env = glyph_pack_env_enabled();
    if (!pinned_env && !pack_env) || frame % 60 != 0 {
        return;
    }
    if pinned_env {
        let [whole, split] =
            [0, 1].map(|i| PINNED_DRAWN[i].swap(0, std::sync::atomic::Ordering::Relaxed));
        rune_core::eprintln_lossy!(
            "rune-pinned: {split} instances split into runs, {whole} drawn unsplit (frame {frame})"
        );
    }
    if pack_env && let Ok(mut guard) = GLYPH_PACK_REPORT.lock() {
        let snap = std::mem::take(&mut *guard);
        if snap.emitted_draws > 0
            || snap.actual_upload_spans > 0
            || snap.compact_upload_glyphs > 0
            || snap.compact_style_upload_bytes > 0
        {
            rune_core::eprintln_lossy!("rune-glyph-pack (frame {frame}): {}", snap.format_summary());
        }
    }
}
