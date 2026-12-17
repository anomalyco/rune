use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::PositionedItem;
use crate::fonts::collection::FamilyId;
use crate::fonts::locale::Language;
use crate::fonts::locale::{FallbackKey, Script};
use rune_core::tok::TextStyle;
use rune_font::{FontRef, name_id};

use crate::fonts::system_fonts::windows_fast_path::*;
use crate::{Span, TextSystem};
use crate::fonts_tests::system_fonts::tests::make_test_font;

struct TempFontDir(PathBuf);

impl TempFontDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-win-fast-path-{}-{}-{}",
            std::process::id(),
            id,
            label,
        ));
        assert!(std::fs::create_dir_all(&dir).is_ok(), "create temp font dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        assert!(std::fs::write(&path, bytes).is_ok(), "write temp font");
        path
    }
}

impl Drop for TempFontDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Packs multiple single-face SFNT buffers into a valid TrueType Collection (`.ttc`).
fn pack_ttc(faces: &[Vec<u8>]) -> Vec<u8> {
    let header_len = 12 + faces.len() * 4;
    let mut face_offsets = Vec::with_capacity(faces.len());
    let mut cursor = header_len;
    for face in faces {
        face_offsets.push(cursor as u32);
        cursor += (face.len() + 3) & !3;
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for &off in &face_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    for (face, &base_off) in faces.iter().zip(&face_offsets) {
        let mut patched = face.clone();
        let num_tables = u16::from_be_bytes([patched[4], patched[5]]) as usize;
        for i in 0..num_tables {
            let off_pos = 12 + i * 16 + 8;
            let rel = u32::from_be_bytes([
                patched[off_pos],
                patched[off_pos + 1],
                patched[off_pos + 2],
                patched[off_pos + 3],
            ]);
            patched[off_pos..off_pos + 4].copy_from_slice(&(rel + base_off).to_be_bytes());
        }
        out.extend_from_slice(&patched);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn shaped_glyphs(ts: &mut TextSystem, text: &str, spans: &[Span], style: TextStyle) -> Vec<(String, u32)> {
    let layout = ts.layout_rich(text, spans, style, 1.0, None);
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let font = gr.run().font();
            let family = FontRef::from_index(font.blob.as_ref(), font.index)
                .ok()
                .and_then(|f| f.name().ok())
                .and_then(|n| {
                    n.localized_strings(name_id::FAMILY)
                        .english_or_first()
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            for g in gr.glyphs() {
                out.push((family.clone(), g.id));
            }
        }
    }
    out
}

fn make_fast_path_ts(dir: &Path) -> TextSystem {
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.font_state.fallbacks.windows_fast.test_fonts_dir = Some(dir.to_path_buf());
    ts
}

#[test]
fn simplified_chinese_locale_filter_preserves_japanese_korean_traditional_and_unspecified() {
    for locale in [
        Some("zh"),
        Some("zh-CN"),
        Some("zh-Hans"),
        Some("zh-Hans-CN"),
        Some("zh-SG"),
        Some("zh_Hans_SG"),
    ] {
        assert!(
            is_simplified_chinese_locale(locale),
            "expected Simplified Chinese fast path for locale={locale:?}"
        );
    }

    for locale in [
        None,
        Some(""),
        Some("en-US"),
        Some("ja"),
        Some("ja-JP"),
        Some("ko"),
        Some("ko-KR"),
        Some("zh-TW"),
        Some("zh-Hant"),
        Some("zh-Hant-TW"),
        Some("zh-HK"),
        Some("zh-MO"),
        Some("zh_TW"),
    ] {
        assert!(
            !is_simplified_chinese_locale(locale),
            "must preserve DirectWrite locale priority for locale={locale:?}"
        );
    }
}

#[test]
fn msyh_weight_and_segoe_style_selection_match_direct_write_nearest() {
    assert_eq!(MsyhWeights::for_weight(290.0), MsyhWeights::LIGHT);
    assert_eq!(MsyhWeights::for_weight(345.0), MsyhWeights::LIGHT);
    assert_eq!(MsyhWeights::for_weight(346.0), MsyhWeights::REGULAR);
    assert_eq!(MsyhWeights::for_weight(400.0), MsyhWeights::REGULAR);
    assert_eq!(MsyhWeights::for_weight(530.0), MsyhWeights::REGULAR);
    assert_eq!(MsyhWeights::for_weight(549.0), MsyhWeights::REGULAR);
    assert_eq!(MsyhWeights::for_weight(550.0), MsyhWeights::BOLD);
    assert_eq!(MsyhWeights::for_weight(700.0), MsyhWeights::BOLD);
    assert_eq!(MsyhWeights::for_weight(f32::NAN), MsyhWeights::REGULAR);

    assert_eq!(SegoeStyles::for_style(325.0, false), SegoeStyles::LIGHT);
    assert_eq!(SegoeStyles::for_style(326.0, false), SegoeStyles::SEMILIGHT);
    assert_eq!(SegoeStyles::for_style(375.0, false), SegoeStyles::SEMILIGHT);
    assert_eq!(SegoeStyles::for_style(376.0, false), SegoeStyles::REGULAR);
    assert_eq!(SegoeStyles::for_style(499.0, false), SegoeStyles::REGULAR);
    assert_eq!(SegoeStyles::for_style(500.0, false), SegoeStyles::SEMIBOLD);
    assert_eq!(SegoeStyles::for_style(649.0, false), SegoeStyles::SEMIBOLD);
    assert_eq!(SegoeStyles::for_style(650.0, false), SegoeStyles::BOLD);
    assert_eq!(SegoeStyles::for_style(400.0, true), SegoeStyles::ITALIC);
    assert_eq!(SegoeStyles::for_style(600.0, true), SegoeStyles::SEMIBOLD_ITALIC);
    assert_eq!(SegoeStyles::for_style(700.0, true), SegoeStyles::BOLD_ITALIC);
    assert_eq!(SegoeStyles::for_style(f32::NAN, false), SegoeStyles::REGULAR);
}

#[test]
fn msyh_ttf_and_missing_weight_fallback_behavior() {
    let ttf_dir = TempFontDir::new("msyh-ttf");
    let ttf_path = ttf_dir.write("msyh.ttf", &make_test_font("Microsoft YaHei", &['中'], false));

    let entries = load_msyh_entries_in(ttf_dir.path(), MsyhWeights::BOLD);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, ttf_path);

    let cached = try_cached_msyh_entries_in(ttf_dir.path(), MsyhWeights::BOLD);
    assert_eq!(cached.as_ref().map(Vec::len), Some(1));
    assert_eq!(cached.as_ref().map(|e| e[0].0.as_path()), Some(ttf_path.as_path()));

    let empty_dir = TempFontDir::new("msyh-empty");
    assert!(try_cached_msyh_entries_in(empty_dir.path(), MsyhWeights::REGULAR).is_none());
    assert!(load_msyh_entries_in(empty_dir.path(), MsyhWeights::REGULAR).is_empty());
    assert_eq!(try_cached_msyh_entries_in(empty_dir.path(), MsyhWeights::REGULAR).map(|e| e.len()), Some(0));
}

#[test]
fn layout_rich_cjk_fast_path_sync_registers_only_yahei_handles_second_locale_and_upgrades_weight() {
    let dir = TempFontDir::new("e2e-cjk-sync");
    let face0 = make_test_font("Microsoft YaHei", &['你', '好', '中', '文'], false);
    let face1 = make_test_font("Microsoft YaHei UI", &['你', '好', '中', '文', '隐'], false);
    let msyh_path = dir.write("msyh.ttc", &pack_ttc(&[face0, face1]));

    let bold_face0 = make_test_font("Microsoft YaHei", &['你', '好', '中', '文'], false);
    let bold_face1 = make_test_font("Microsoft YaHei UI", &['你', '好', '中', '文'], false);
    let msyhbd_path = dir.write("msyhbd.ttc", &pack_ttc(&[bold_face0, bold_face1]));
    let msyhl_path = dir.write("msyhl.ttc", &make_test_font("Microsoft YaHei", &['你'], false));

    let mut ts = make_fast_path_ts(dir.path());
    let regular = TextStyle::new(14.0, 400.0);
    let epoch0 = ts.text_epoch();

    // 1. Regular Han text loads ONLY `msyh.ttc`, registers ONLY `Microsoft YaHei` (never `UI`).
    let glyphs = shaped_glyphs(&mut ts, "你好", &[], regular);
    assert_eq!(glyphs.len(), 2);
    assert!(
        glyphs.iter().all(|(fam, gid)| fam == "Microsoft YaHei" && *gid != 0),
        "Han text must shape in Microsoft YaHei: {glyphs:?}"
    );
    assert!(ts.text_epoch() > epoch0, "sync fast-path registration must advance text_epoch");
    assert!(ts.font_state.font_files.contains_key(&msyh_path));
    assert!(!ts.font_state.font_files.contains_key(&msyhbd_path), "regular layout must not load msyhbd.ttc");
    assert!(!ts.font_state.font_files.contains_key(&msyhl_path), "regular layout must not load msyhl.ttc");
    assert_eq!(ts.font_state.font_files.len(), 1);
    assert_eq!(ts.font_state.fallbacks.system_cjk.len(), 1);
    assert_eq!(ts.font_state.fallbacks.cjk_families.len(), 1);
    let yahei_id = ts.font_state.fallbacks.system_cjk[0];
    assert_eq!(ts.font_state.fonts.family_name(yahei_id).as_deref(), Some("Microsoft YaHei"));
    for script in [b"Hani", b"Hira", b"Kana", b"Hang", b"Bopo"] {
        let registered: Vec<FamilyId> = ts
            .font_state.fonts
            .fallback_families(FallbackKey::new(Script::from_bytes(*script), None));
        assert_eq!(registered, vec![yahei_id]);
    }
    // Face-0 coverage check excludes face-1-only `'隐'`.
    let msyh_entries = load_msyh_entries_in(dir.path(), MsyhWeights::REGULAR);
    assert_eq!(uncovered_chars_in_blobs(&msyh_entries, 0, &['你', '隐']), vec!['隐']);

    // 2. Switching to another Simplified Chinese locale (`zh-SG` after `zh-CN`) filters against
    // already-loaded `Microsoft YaHei` and does NOT fall through to platform fallback.
    ts.set_language(Language::parse("zh-SG").ok());
    let sg_glyphs = shaped_glyphs(&mut ts, "中文", &[], regular);
    assert_eq!(sg_glyphs.len(), 2);
    assert!(sg_glyphs.iter().all(|(fam, gid)| fam == "Microsoft YaHei" && *gid != 0));
    assert_eq!(ts.font_state.font_files.len(), 1, "zh-SG after zh-CN must not hit DirectWrite or load extra files");

    // 3. Bold span on already-asked Han text triggers lazy `msyhbd.ttc` weight upgrade only.
    let epoch_before_bold = ts.text_epoch();
    let bold_span = [Span::new(0, "你好".len()).weight(700.0)];
    let bold_glyphs = shaped_glyphs(&mut ts, "你好", &bold_span, regular);
    assert_eq!(bold_glyphs.len(), 2);
    assert!(ts.font_state.font_files.contains_key(&msyhbd_path), "bold CJK must load msyhbd.ttc on demand");
    assert!(!ts.font_state.font_files.contains_key(&msyhl_path), "bold CJK must not load msyhl.ttc");
    assert_eq!(ts.font_state.font_files.len(), 2);
    assert!(ts.text_epoch() > epoch_before_bold, "loading msyhbd.ttc must invalidate shaped caches");
    assert_eq!(
        ts.font_state.fallbacks.windows_fast.msyh,
        MsyhState::Ready {
            loaded: MsyhWeights::REGULAR.union(MsyhWeights::BOLD),
            used: true,
        }
    );
}

#[test]
fn layout_rich_async_cjk_two_layouts_before_arrival_holds_back_and_relayouts() {
    let dir = TempFontDir::new("e2e-cjk-async");
    let face0 = make_test_font("Microsoft YaHei", &['你', '好', '世', '界'], false);
    let face1 = make_test_font("Microsoft YaHei UI", &['你', '好', '世', '界'], false);
    let msyh_path = dir.write("msyh.ttc", &pack_ttc(&[face0, face1]));

    let mut ts = make_fast_path_ts(dir.path());
    let (tx, rx) = mpsc::channel();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        tx.send(()).ok();
    })));
    let regular = TextStyle::new(14.0, 400.0);

    // Frame 0, Layout 1: cold miss dispatches `msyh.ttc` on the worker with zero UI-thread I/O.
    let _ = ts.layout_rich("你好", &[], regular, 1.0, None);
    assert!(ts.font_state.font_files.is_empty(), "live window must not load font files synchronously on cold miss");
    assert!(matches!(
        ts.font_state.fallbacks.windows_fast.msyh,
        MsyhState::Pending { pending, held_back: false, .. } if pending == MsyhWeights::REGULAR
    ));

    // Frame 0, Layout 2 (different Han chars before worker result arrives): must hold back
    // without marking `'世'`/`'界'` asked and without starting a DirectWrite CJK job.
    let _ = ts.layout_rich("世界", &[], regular, 1.0, None);
    assert!(!ts.font_state.fallbacks.asked.contains(&'世'));
    assert!(!ts.font_state.fallbacks.asked.contains(&'界'));
    assert!(matches!(
        ts.font_state.fallbacks.windows_fast.msyh,
        MsyhState::Pending { held_back: true, .. }
    ));

    // Exactly ONE worker completion arrives; follow_async_fallbacks registers `Microsoft YaHei`.
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "background worker must wake live window after loading msyh.ttc"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "held-back second layout must not enqueue a second worker/DirectWrite job"
    );
    assert!(ts.follow_async_fallbacks());
    assert_eq!(
        ts.font_state.fallbacks.windows_fast.msyh,
        MsyhState::Ready { loaded: MsyhWeights::REGULAR, used: true }
    );
    assert!(ts.font_state.font_files.contains_key(&msyh_path));
    assert_eq!(ts.font_state.font_files.len(), 1);
    assert_eq!(ts.font_state.fallbacks.system_cjk.len(), 1);

    // Relayout of Layout 2 shapes in `Microsoft YaHei` with zero extra wakes or files.
    let glyphs = shaped_glyphs(&mut ts, "世界", &[], regular);
    assert_eq!(glyphs.len(), 2);
    assert!(glyphs.iter().all(|(fam, gid)| fam == "Microsoft YaHei" && *gid != 0));
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    assert_eq!(ts.font_state.font_files.len(), 1);
}

#[test]
fn layout_rich_async_segoe_two_layouts_before_arrival_holds_back_preserves_text_symbols_and_upgrades() {
    let dir = TempFontDir::new("e2e-segoe-async");
    // Use symbols Inter lacks (`▾` U+25BE, `▸` U+25B8) and leave `☺` (U+263A) uncovered.
    let reg_path = dir.write("segoeui.ttf", &make_test_font("Segoe UI", &['▾', '▸'], false));
    let bold_path = dir.write("segoeuib.ttf", &make_test_font("Segoe UI", &['▾', '▸'], false));

    let mut ts = make_fast_path_ts(dir.path());
    // Seed colour emoji first to verify `Segoe UI` inserts ahead of emoji.
    ts.font_state.emoji = Some("Sys Emoji");
    ts.font_state.symbol_families.push("Sys Emoji");
    let (tx, rx) = mpsc::channel();
    ts.set_async_fallback_waker(Some(Arc::new(move || {
        tx.send(()).ok();
    })));
    let regular = TextStyle::new(14.0, 400.0);

    // Frame 0, Layout 1: cold miss dispatches `segoeui.ttf` on the worker with `text_symbols_pending`.
    let _ = ts.layout_rich("Open ▾", &[], regular, 1.0, None);
    assert!(ts.font_state.font_files.is_empty());
    assert!(!ts.font_state.fallbacks.text_symbols);
    assert!(matches!(
        ts.font_state.fallbacks.windows_fast.segoe,
        SegoeState::Pending {
            pending,
            text_symbols_pending: true,
            held_back: false,
            ..
        } if pending == SegoeStyles::REGULAR
    ));

    // Frame 0, Layout 2 (different symbols including uncovered `☺` before worker result arrives):
    // must hold back without marking `'▸'`/`'☺'` asked or queueing a duplicate `WINDOWS_TEXT_SYMBOLS` job.
    let _ = ts.layout_rich("Arrow ▸ Smile ☺", &[], regular, 1.0, None);
    assert!(!ts.font_state.fallbacks.asked.contains(&'▸'));
    assert!(!ts.font_state.fallbacks.asked.contains(&'☺'));
    assert!(!ts.font_state.fallbacks.text_symbols);
    assert!(matches!(
        ts.font_state.fallbacks.windows_fast.segoe,
        SegoeState::Pending { held_back: true, .. }
    ));

    // Exactly ONE wake arrives; `segoeui.ttf` covered `'▾'`, so `text_symbols` stays false.
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "background worker must wake live window after loading segoeui.ttf"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "held-back second layout must not enqueue a second worker/DirectWrite job"
    );
    assert!(ts.follow_async_fallbacks());
    assert_eq!(ts.font_state.fallbacks.windows_fast.segoe, SegoeState::Ready { loaded: SegoeStyles::REGULAR });
    assert!(!ts.font_state.fallbacks.text_symbols, "covered segoeui.ttf must leave text_symbols=false");
    assert_eq!(ts.font_state.symbol_families, vec!["Segoe UI", "Sys Emoji"]);
    assert!(ts.font_state.font_files.contains_key(&reg_path));
    assert!(!ts.font_state.font_files.contains_key(&bold_path));

    // Relayout of covered `"Arrow ▸"` shapes in `Segoe UI` with zero extra wakes.
    let arrow = shaped_glyphs(&mut ts, "▸", &[], regular);
    assert_eq!(arrow.len(), 1);
    assert_eq!(arrow[0].0, "Segoe UI");
    assert_ne!(arrow[0].1, 0);
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());

    // Bold `"Open ▾"` triggers lazy `segoeuib.ttf` upgrade on worker without setting `text_symbols`.
    let _ = ts.layout_rich("Open ▾", &[], TextStyle::new(14.0, 700.0), 1.0, None);
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    assert!(ts.follow_async_fallbacks());
    assert!(ts.font_state.font_files.contains_key(&bold_path));
    assert!(!ts.font_state.fallbacks.text_symbols);
    assert_eq!(
        ts.font_state.fallbacks.windows_fast.segoe,
        SegoeState::Ready { loaded: SegoeStyles::REGULAR.union(SegoeStyles::BOLD) }
    );
}

#[test]
fn state_machines_deduplicate_pending_text_symbols_and_force_relayout_when_empty_held_back_settles() {
    // Empty worker result with held-back sibling still requests relayout so waiters re-evaluate.
    let mut msyh = MsyhState::Idle;
    assert_eq!(step_msyh(&mut msyh, MsyhEvent::Request(MsyhWeights::REGULAR)), MsyhEffect::Load(MsyhWeights::REGULAR));
    step_msyh(&mut msyh, MsyhEvent::Enqueue(MsyhWeights::REGULAR));
    assert_eq!(step_msyh(&mut msyh, MsyhEvent::Request(MsyhWeights::REGULAR)), MsyhEffect::HoldBack);
    assert_eq!(
        step_msyh(&mut msyh, MsyhEvent::Complete { weights: MsyhWeights::REGULAR, registered_yahei: false }),
        MsyhEffect::Settled { newly_loaded: true, relayout_held_back: true }
    );
    assert_eq!(msyh, MsyhState::Ready { loaded: MsyhWeights::REGULAR, used: false });

    // While `text_symbols_pending` is active on an in-flight Segoe job, a different-style
    // `needs_symbols` request is held back rather than queueing a second concurrent
    // `WINDOWS_TEXT_SYMBOLS` load.
    let mut segoe = SegoeState::Ready { loaded: SegoeStyles::REGULAR };
    step_segoe(&mut segoe, SegoeEvent::Enqueue { styles: SegoeStyles::BOLD, with_text_symbols: true });
    assert_eq!(
        step_segoe(
            &mut segoe,
            SegoeEvent::Request {
                styles: SegoeStyles::ITALIC,
                needs_text_symbols: true,
                text_symbols_loaded: false,
            }
        ),
        SegoeEffect::HoldBack
    );
    assert_eq!(
        step_segoe(&mut segoe, SegoeEvent::Complete { styles: SegoeStyles::BOLD, checked_text_symbols: true }),
        SegoeEffect::Settled { newly_loaded: true, relayout_held_back: true }
    );
    assert_eq!(
        segoe,
        SegoeState::Ready { loaded: SegoeStyles::REGULAR.union(SegoeStyles::BOLD) }
    );
    assert!(needs_windows_text_symbols(&['☺']));
    assert!(!needs_windows_text_symbols(&['🚀']));
    assert!(!needs_windows_text_symbols(&[]));
}
