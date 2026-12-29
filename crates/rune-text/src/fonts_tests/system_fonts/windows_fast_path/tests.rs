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
    let _marks = rune_core::marks::test_scope();
    let _ = rune_core::marks::presented();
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
    let _marks = rune_core::marks::test_scope();
    let _ = rune_core::marks::presented();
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

#[test]
fn direct_locale_script_and_family_lookup_matches_expected_windows_primaries() {
    for locale in ["zh", "zh-CN", "zh-cn", "zh-Hans", "zh-SG", "ZH_HANS_SG"] {
        assert_eq!(primary_files_for_locale(Some(locale)), Some(&["msyh.ttc", "msyh.ttf"][..]), "{locale}");
    }
    for locale in ["zh-TW", "zh-HK", "zh-MO", "zh-Hant", "zh-hant-tw", "zh_TW"] {
        assert_eq!(primary_files_for_locale(Some(locale)), Some(&["msjh.ttc", "msjh.ttf"][..]), "{locale}");
    }
    for locale in ["ja", "ja-JP", "JA_jp"] {
        assert_eq!(
            primary_files_for_locale(Some(locale)),
            Some(&["YuGothR.ttc", "YuGothM.ttc", "meiryo.ttc"][..]),
            "{locale}"
        );
    }
    for locale in ["ko", "ko-KR", "KO_kr"] {
        assert_eq!(primary_files_for_locale(Some(locale)), Some(&["malgun.ttf"][..]), "{locale}");
    }
    for locale in [None, Some(""), Some("en-US"), Some("fr-FR")] {
        assert_eq!(primary_files_for_locale(locale), None, "{locale:?}");
    }

    assert_eq!(primary_files_for_family("Microsoft YaHei"), Some(&["msyh.ttc", "msyh.ttf"][..]));
    assert_eq!(primary_files_for_family("microsoft yahei"), Some(&["msyh.ttc", "msyh.ttf"][..]));
    assert_eq!(primary_files_for_family("Microsoft YaHei UI"), Some(&["msyh.ttc", "msyh.ttf"][..]));
    assert_eq!(primary_files_for_family("微软雅黑"), Some(&["msyh.ttc", "msyh.ttf"][..]));
    assert_eq!(primary_files_for_family("Microsoft JhengHei"), Some(&["msjh.ttc", "msjh.ttf"][..]));
    assert_eq!(primary_files_for_family("微軟正黑體"), Some(&["msjh.ttc", "msjh.ttf"][..]));
    assert_eq!(
        primary_files_for_family("Yu Gothic"),
        Some(&["YuGothR.ttc", "YuGothM.ttc", "meiryo.ttc"][..])
    );
    assert_eq!(primary_files_for_family("Meiryo"), Some(&["meiryo.ttc"][..]));
    assert_eq!(primary_files_for_family("Malgun Gothic"), Some(&["malgun.ttf"][..]));
    assert_eq!(primary_files_for_family("Segoe UI"), Some(&["segoeui.ttf"][..]));
    assert_eq!(primary_files_for_family("Nirmala UI"), Some(&["Nirmala.ttf", "Nirmala.ttc"][..]));
    assert_eq!(primary_files_for_family("Leelawadee UI"), Some(&["LeelawUI.ttf"][..]));
    assert_eq!(primary_files_for_family("Consolas"), Some(&["consola.ttf"][..]));
    assert_eq!(primary_files_for_family("Cascadia Mono"), Some(&["CascadiaMono.ttf"][..]));
    assert_eq!(primary_files_for_family("Cascadia Code"), Some(&["CascadiaCode.ttf"][..]));
    assert_eq!(primary_files_for_family("Unknown Font"), None);

    assert_eq!(primary_spec_for_script(b"Arab").map(|s| s.files), Some(&["segoeui.ttf"][..]));
    assert_eq!(primary_spec_for_script(b"Hebr").map(|s| s.files), Some(&["segoeui.ttf"][..]));
    assert_eq!(
        primary_spec_for_script(b"Deva").map(|s| s.files),
        Some(&["Nirmala.ttf", "Nirmala.ttc"][..])
    );
    assert_eq!(primary_spec_for_script(b"Thai").map(|s| s.files), Some(&["LeelawUI.ttf"][..]));
    assert_eq!(primary_spec_for_script(b"Mymr").map(|s| s.files), Some(&["mmrtext.ttf"][..]));
    assert_eq!(primary_spec_for_script(b"Latn"), None);
}

#[test]
fn try_load_primary_from_dir_records_missing_once_and_loads_existing() {
    let spec = primary_spec_for_family("Microsoft JhengHei").expect("msjh spec");
    let empty = TempFontDir::new("direct-missing");
    let mut attempted = 0u16;
    assert!(try_load_primary_from_dir(empty.path(), spec, &mut attempted).is_none());
    assert_ne!(attempted & spec.bit, 0);

    // Writing the file after the initial miss must not re-probe it once recorded in `attempted`.
    empty.write("msjh.ttc", &make_test_font("Microsoft JhengHei", &['繁'], false));
    assert!(try_load_primary_from_dir(empty.path(), spec, &mut attempted).is_none());

    let present = TempFontDir::new("direct-present");
    let expected = present.write("msjh.ttc", &make_test_font("Microsoft JhengHei", &['繁'], false));
    let mut fresh = 0u16;
    let (loaded_path, _) =
        try_load_primary_from_dir(present.path(), spec, &mut fresh).expect("load msjh.ttc");
    assert_eq!(loaded_path, expected);
    assert_ne!(fresh & spec.bit, 0);
}

#[test]
fn pre_first_frame_sync_maps_primary_and_keeps_secondary_weight_and_post_frame_async() {
    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-boot");
    let msyh_path = dir.write(
        "msyh.ttc",
        &pack_ttc(&[
            make_test_font("Microsoft YaHei", &['你', '好'], false),
            make_test_font("Microsoft YaHei UI", &['你', '好'], false),
        ]),
    );
    let msyhbd_path = dir.write("msyhbd.ttc", &make_test_font("Microsoft YaHei", &['你', '好'], false));
    let msjh_path = dir.write(
        "msjh.ttc",
        &pack_ttc(&[
            make_test_font("Microsoft JhengHei", &['繁', '體'], false),
            make_test_font("Microsoft JhengHei UI", &['繁', '體'], false),
        ]),
    );
    let segoe_path = dir.write("segoeui.ttf", &make_test_font("Segoe UI", &['▾'], false));

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);

    // Before first present: bold Han maps regular `msyh.ttc` synchronously and keeps `msyhbd.ttc` async.
    let glyphs = shaped_glyphs(&mut ts, "你好", &[], TextStyle::new(14.0, 700.0));
    assert_eq!(glyphs.len(), 2);
    assert!(glyphs.iter().all(|(fam, gid)| fam == "Microsoft YaHei" && *gid != 0));
    assert!(ts.font_state.font_files.contains_key(&msyh_path));
    assert!(!ts.font_state.font_files.contains_key(&msyhbd_path));
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 1);
    assert!(!ts.font_state.fallbacks.async_load.has_unresolved_pending());
    assert!(matches!(
        ts.font_state.fallbacks.windows_fast.msyh,
        MsyhState::Pending { loaded, pending, .. }
            if loaded == MsyhWeights::REGULAR && pending == MsyhWeights::BOLD
    ));

    // Before first present: Traditional Chinese maps regular `msjh.ttc` synchronously and queues
    // its non-unresolved full-family upgrade once on the async worker.
    ts.set_language(Language::parse("zh-TW").ok());
    let tc_glyphs = shaped_glyphs(&mut ts, "繁體", &[], TextStyle::new(14.0, 400.0));
    assert_eq!(tc_glyphs.len(), 2);
    assert!(tc_glyphs.iter().all(|(fam, gid)| fam == "Microsoft JhengHei" && *gid != 0));
    assert!(ts.font_state.font_files.contains_key(&msjh_path));
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 2);
    assert!(!ts.font_state.fallbacks.async_load.has_unresolved_pending());

    let has_mark = |name: &str| rune_core::marks::marks().iter().any(|(n, _)| *n == name);
    assert!(has_mark("text.fallback.loaded"));
    assert!(has_mark("text.fallback.queued"));
    ts.end_runtime_frame();
    assert!(rune_core::marks::presented());
    assert!(has_mark("text.complete"));

    // After first present: new cold misses stay on the async worker.
    let _ = ts.layout_rich("Open ▾", &[], TextStyle::new(14.0, 400.0), 1.0, None);
    assert!(!ts.font_state.font_files.contains_key(&segoe_path));
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 3);
    assert!(ts.font_state.fallbacks.async_load.has_unresolved_pending());
}

#[test]
fn pre_first_frame_load_installed_maps_known_windows_primary_and_localized_alias() {
    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-installed");
    let msyh_path = dir.write(
        "msyh.ttc",
        &pack_ttc(&[
            make_test_font("Microsoft YaHei", &['中'], false),
            make_test_font("Microsoft YaHei UI", &['中'], false),
        ]),
    );

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.font_state.fallbacks.async_load.fail_enqueue = true;
    ts.load_installed("Microsoft YaHei");
    assert!(ts.font_state.font_files.contains_key(&msyh_path));
    assert!(ts.font_state.family_aliases.resolve_id(&ts.font_state.fonts, "Microsoft YaHei").is_some());

    let mut localized = make_fast_path_ts(dir.path());
    localized.set_async_fallback_waker(Some(Arc::new(|| {})));
    localized.font_state.fallbacks.async_load.fail_enqueue = true;
    localized.load_installed("微软雅黑");
    assert!(localized.font_state.family_aliases.resolve_id(&localized.font_state.fonts, "微软雅黑").is_some());
}

#[test]
fn fallback_marks_defer_loaded_and_text_complete_until_async_face_arrives() {
    use crate::fonts::system_fonts::async_load::{CjkResult, FallbackResult};

    let _marks = rune_core::marks::test_scope();
    let empty = TempFontDir::new("direct-marks-empty");
    let mut ts = make_fast_path_ts(empty.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);

    // Bold Han with missing `msyh.ttc` queues a deferred CjkJob directly without hitting OS caches.
    let _ = ts.layout_rich("你好", &[], TextStyle::new(14.0, 700.0), 1.0, None);
    let has_mark = |name: &str| rune_core::marks::marks().iter().any(|(n, _)| *n == name);
    assert!(has_mark("text.fallback.begin"));
    assert!(has_mark("text.fallback.queued"));
    assert!(!has_mark("text.fallback.loaded"));

    ts.end_runtime_frame();
    assert!(rune_core::marks::presented());
    assert!(!has_mark("text.complete"));

    // Subsequent frame while the async fallback is still pending still holds back `text.complete`.
    ts.end_runtime_frame();
    assert!(!rune_core::marks::presented());
    assert!(!has_mark("text.complete"));

    let blob =
        crate::fonts::blob::FontBlob::from_vec(make_test_font("Mock CJK 73990", &['你', '好'], false));
    ts.font_state.fallbacks.async_load.push_unresolved_for_test(FallbackResult::Cjk(Box::new(CjkResult {
        entries: vec![(PathBuf::from("mock-cjk-73990.ttf"), blob)],
        msyh_entries: Vec::new(),
        msyh_weights: MsyhWeights::BOLD,
    })));
    assert!(ts.follow_async_fallbacks());
    assert!(has_mark("text.fallback.loaded"));
    assert!(!ts.font_state.fallbacks.async_load.has_unresolved_pending());

    ts.end_runtime_frame();
    let _ = rune_core::marks::presented();
    assert!(has_mark("text.complete"));
}

#[test]
fn pre_first_frame_cjk_regular_only_queues_full_family_upgrade_once() {
    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-cjk-upgrade");
    let msjh_path = dir.write("msjh.ttc", &make_test_font("Microsoft JhengHei", &['繁', '體'], false));
    let yugoth_path = dir.write("YuGothR.ttc", &make_test_font("Yu Gothic", &['あ', 'い'], false));
    let malgun_path = dir.write("malgun.ttf", &make_test_font("Malgun Gothic", &['한', '글'], false));

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);
    let regular = TextStyle::new(14.0, 400.0);

    for (tag, sample, expected_path, expected_count) in [
        ("zh-TW", "繁", &msjh_path, 1usize),
        ("ja-JP", "あ", &yugoth_path, 2usize),
        ("ko-KR", "한", &malgun_path, 3usize),
    ] {
        ts.set_language(Language::parse(tag).ok());
        let glyphs = shaped_glyphs(&mut ts, sample, &[], regular);
        assert!(glyphs.iter().all(|(_, gid)| *gid != 0), "{tag}: {glyphs:?}");
        assert!(ts.font_state.font_files.contains_key(expected_path), "{tag}");
        assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), expected_count, "{tag}");
        assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0, "{tag}");
    }

    // Repeat regular layouts across the same locales must not duplicate primary files or upgrades.
    for (tag, sample) in [("zh-TW", "體"), ("ja-JP", "い"), ("ko-KR", "글")] {
        ts.set_language(Language::parse(tag).ok());
        let _ = shaped_glyphs(&mut ts, sample, &[], regular);
    }
    assert_eq!(ts.font_state.font_files.len(), 3);
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 3);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);
}

#[test]
fn per_job_unresolved_tracking_survives_ready_queue_and_clears_while_upgrade_runs() {
    use crate::fonts::system_fonts::async_load::{CjkResult, FallbackJob, FallbackResult};

    let _marks = rune_core::marks::test_scope();
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);

    // Enqueue 1 unresolved job and 1 non-unresolved upgrade job.
    assert!(ts.font_state.fallbacks.async_load.enqueue_with_unresolved(FallbackJob::Math, true));
    assert!(ts.font_state.fallbacks.async_load.enqueue(FallbackJob::InstalledFamily {
        name: "Yu Gothic".to_owned(),
    }));
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 2);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);
    assert!(ts.async_fallbacks_unresolved());

    // Push the unresolved completion: must stay unresolved while sitting undrained in the inbox.
    ts.font_state.fallbacks.async_load.push_unresolved_for_test(FallbackResult::Math {
        entries: Vec::new(),
    });
    assert!(ts.async_fallbacks_ready());
    assert!(ts.async_fallbacks_unresolved());

    // Draining clears unresolved immediately even though the upgrade job is still pending.
    let _ = ts.follow_async_fallbacks();
    assert!(!ts.async_fallbacks_ready());
    assert!(!ts.async_fallbacks_unresolved());
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 1);

    // Reverse order: draining a non-unresolved upgrade while an unresolved job is in flight keeps it true.
    assert!(ts.font_state.fallbacks.async_load.enqueue_with_unresolved(FallbackJob::Math, true));
    assert!(ts.async_fallbacks_unresolved());
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::InstalledFamily {
        name: "Yu Gothic".to_owned(),
        entries: Vec::new(),
    });
    let _ = ts.follow_async_fallbacks();
    assert!(ts.async_fallbacks_unresolved());
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 1);

    ts.font_state.fallbacks.async_load.push_unresolved_for_test(FallbackResult::Cjk(Box::new(
        CjkResult {
            entries: Vec::new(),
            msyh_entries: Vec::new(),
            msyh_weights: MsyhWeights::NONE,
        },
    )));
    let _ = ts.follow_async_fallbacks();
    assert!(!ts.async_fallbacks_unresolved());
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 0);
}

#[test]
fn invalid_font_does_not_emit_fallback_loaded_and_sync_plus_queue_emit_both() {
    use crate::fonts::system_fonts::async_load::{CjkResult, FallbackResult};

    let has_mark = |name: &str| rune_core::marks::marks().iter().any(|(n, _)| *n == name);
    {
        let _marks = rune_core::marks::test_scope();
        let bad_dir = TempFontDir::new("direct-corrupt");
        bad_dir.write("msyh.ttc", b"not-a-valid-sfnt-font");
        let mut ts = make_fast_path_ts(bad_dir.path());
        ts.set_async_fallback_waker(Some(Arc::new(|| {})));
        ts.set_defer_async_fallbacks_for_test(true);

        let _ = ts.layout_rich("你好", &[], TextStyle::new(14.0, 700.0), 1.0, None);
        assert_eq!(ts.font_state.font_files.len(), 1);
        assert_eq!(ts.font_state.font_files.registered_len(), 0);
        assert!(!has_mark("text.fallback.loaded"));
        assert!(has_mark("text.fallback.queued"));

        let corrupt_blob = crate::fonts::blob::FontBlob::from_vec(b"still-corrupt".to_vec());
        ts.font_state.fallbacks.async_load.push_unresolved_for_test(FallbackResult::Cjk(Box::new(
            CjkResult {
                entries: vec![(PathBuf::from("corrupt-73990.ttf"), corrupt_blob)],
                msyh_entries: Vec::new(),
                msyh_weights: MsyhWeights::BOLD,
            },
        )));
        let _ = ts.follow_async_fallbacks();
        assert_eq!(ts.font_state.font_files.registered_len(), 0);
        assert!(!has_mark("text.fallback.loaded"));
    }
    {
        // Valid `msyh.ttc` covers `'你'` while `'𠀀'` remains uncovered and `BOLD` is queued:
        // both `text.fallback.loaded` and `text.fallback.queued` must fire, and `text.complete` waits.
        let _marks = rune_core::marks::test_scope();
        let dir = TempFontDir::new("direct-sync-and-queue");
        dir.write("msyh.ttc", &make_test_font("Microsoft YaHei", &['你'], false));
        let mut ts = make_fast_path_ts(dir.path());
        ts.set_async_fallback_waker(Some(Arc::new(|| {})));
        ts.set_defer_async_fallbacks_for_test(true);

        let _ = ts.layout_rich("你𠀀", &[], TextStyle::new(14.0, 700.0), 1.0, None);
        assert_eq!(ts.font_state.font_files.registered_len(), 1);
        assert!(has_mark("text.fallback.loaded"));
        assert!(has_mark("text.fallback.queued"));
        assert!(ts.async_fallbacks_unresolved());
        assert!(rune_core::marks::presented());
        assert!(!has_mark("text.complete"));
    }
}

#[test]
fn msyh_and_segoe_skip_disk_reprobe_when_direct_attempted_after_eviction() {
    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-reprobe-skip");
    let msyh_path = dir.write("msyh.ttc", &make_test_font("Microsoft YaHei", &['你'], false));
    let segoe_path = dir.write("segoeui.ttf", &make_test_font("Segoe UI", &['▾'], false));

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);
    // Simulate earlier misses whose negative cache entries were subsequently evicted.
    ts.font_state.fallbacks.windows_fast.direct_attempted |=
        primary_spec_for_family("Microsoft YaHei").expect("msyh").bit
            | primary_spec_for_family("Segoe UI").expect("segoe").bit;

    let _ = ts.layout_rich("你好", &[], TextStyle::new(14.0, 700.0), 1.0, None);
    let _ = ts.layout_rich("Open ▾", &[], TextStyle::new(14.0, 700.0), 1.0, None);
    assert!(!ts.font_state.font_files.contains_key(&msyh_path));
    assert!(!ts.font_state.font_files.contains_key(&segoe_path));
}

#[test]
fn hold_back_promotes_msyh_and_segoe_upgrades_once_and_drains_cleanly() {
    use crate::fonts::system_fonts::async_load::{
        CjkResult, FallbackResult, MissingCharsResult, PendingJobKey,
    };

    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-holdback-promote");
    dir.write("msyh.ttc", &make_test_font("Microsoft YaHei", &['你', '好'], false));
    dir.write("segoeui.ttf", &make_test_font("Segoe UI", &['▾', 'ع'], false));

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);
    let bold = TextStyle::new(14.0, 700.0);

    // Covered bold CJK and symbol queue non-unresolved upgrade jobs.
    let _ = ts.layout_rich("你", &[], bold, 1.0, None);
    let _ = ts.layout_rich("▾", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 2);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);
    assert!(!ts.async_fallbacks_unresolved());

    // Another covered bold Han char must not spuriously promote `Msyh`.
    let _ = ts.layout_rich("好", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);

    // Uncovered bold Han hits `MsyhEffect::HoldBack` and promotes `Msyh` exactly once.
    let _ = ts.layout_rich("𠀀", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);
    let _ = ts.layout_rich("𠀁", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);
    let has_mark = |name: &str| rune_core::marks::marks().iter().any(|(n, _)| *n == name);
    assert!(rune_core::marks::presented());
    assert!(!has_mark("text.complete"));

    // Uncovered bold symbol hits `SegoeEffect::HoldBack` and promotes `Segoe` exactly once.
    let _ = ts.layout_rich("☺", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 2);
    let _ = ts.layout_rich("☹", &[], bold, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 2);
    // Presenting the frame that held back `☺`/`☹` consumes `text_missed` without stamping `text.complete`.
    let _ = rune_core::marks::presented();
    assert!(!has_mark("text.complete"));

    // Drain promoted `Msyh` first: stays unresolved while undrained, then drops 2 -> 1.
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Cjk(Box::new(CjkResult {
        entries: Vec::new(),
        msyh_entries: Vec::new(),
        msyh_weights: MsyhWeights::BOLD,
    })));
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 2);
    let _ = ts.follow_async_fallbacks();
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 1);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);

    // Drain promoted `Segoe`: drops cleanly to 0 with no underflow and unblocks `text.complete`.
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::MissingChars(Box::new(
        MissingCharsResult {
            entries: Vec::new(),
            windows_text_entries: None,
            windows_text_symbols_checked: false,
            windows_segoe_entries: Vec::new(),
            windows_segoe_styles: SegoeStyles::BOLD,
        },
    )));
    let _ = ts.follow_async_fallbacks();
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 0);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);
    assert!(!ts.font_state.fallbacks.async_load.promote_unresolved(PendingJobKey::Msyh));
    assert!(!ts.font_state.fallbacks.async_load.promote_unresolved(PendingJobKey::Segoe));
    ts.end_runtime_frame();
    let _ = rune_core::marks::presented();
    assert!(has_mark("text.complete"));
}

#[test]
fn pending_script_promotes_once_when_uncovered_char_arrives() {
    use crate::fonts::system_fonts::async_load::{FallbackResult, PendingJobKey};

    let arab_idx = crate::fonts::fallback::SCRIPT_FONTS
        .iter()
        .position(|f| f.script == b"Arab")
        .expect("Arab script entry");
    let _marks = rune_core::marks::test_scope();
    let dir = TempFontDir::new("direct-script-promote");
    dir.write("segoeui.ttf", &make_test_font("Segoe UI", &['ع'], false));

    let mut ts = make_fast_path_ts(dir.path());
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.set_defer_async_fallbacks_for_test(true);
    let regular = TextStyle::new(14.0, 400.0);

    // Covered Arabic char maps `segoeui.ttf` synchronously and queues `Script` with `unresolved = false`.
    let _ = ts.layout_rich("ع", &[], regular, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 1);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);

    // Uncovered Arabic char promotes the pending `Script` job once.
    let _ = ts.layout_rich("گ", &[], regular, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);
    let _ = ts.layout_rich("پ", &[], regular, 1.0, None);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 1);

    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Script {
        index: arab_idx,
        entries: Vec::new(),
        mono_entries: None,
    });
    let _ = ts.follow_async_fallbacks();
    assert_eq!(ts.font_state.fallbacks.async_load.pending_jobs(), 0);
    assert_eq!(ts.font_state.fallbacks.async_load.unresolved_jobs(), 0);
    assert!(!ts.font_state.fallbacks.async_load.promote_unresolved(PendingJobKey::Script(arab_idx as u8)));

    // Same-layout case: covered `ع` precedes uncovered `گ` in one call; must promote immediately.
    let _marks2 = rune_core::marks::test_scope();
    let mut same = make_fast_path_ts(dir.path());
    same.set_async_fallback_waker(Some(Arc::new(|| {})));
    same.set_defer_async_fallbacks_for_test(true);
    let _ = same.layout_rich("عگ", &[], regular, 1.0, None);
    assert_eq!(same.font_state.fallbacks.async_load.pending_jobs(), 1);
    assert_eq!(same.font_state.fallbacks.async_load.unresolved_jobs(), 1);
    assert!(rune_core::marks::presented());
    assert!(!rune_core::marks::marks().iter().any(|(n, _)| *n == "text.complete"));
}

#[test]
fn cjk_result_registers_extra_entries_even_when_msyh_also_registers() {
    use crate::fonts::system_fonts::async_load::{CjkResult, FallbackResult};
    use crate::fonts::blob::FontBlob;
    let mut ts = TextSystem::new_local(&[], ("Inter", "ui-monospace"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    let msyh = FontBlob::from_vec(make_test_font("Microsoft YaHei", &['你'], false));
    let ext = FontBlob::from_vec(make_test_font("Mock CJK Ext 73990", &['𠀀'], false));
    ts.font_state.fallbacks.async_load.push_for_test(FallbackResult::Cjk(Box::new(CjkResult {
        entries: vec![(PathBuf::from("mock-ext-73990.ttf"), ext)],
        msyh_entries: vec![(PathBuf::from("mock-msyh-73990.ttf"), msyh)],
        msyh_weights: MsyhWeights::REGULAR,
    })));
    assert!(ts.follow_async_fallbacks());
    assert_eq!(ts.font_state.font_files.registered_len(), 2);
}
