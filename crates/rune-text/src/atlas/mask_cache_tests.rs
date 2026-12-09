use super::*;

static ICON: Icon = Icon {
    name: "corner",
    view: 16.0,
    body: r#"<path d="M2 2h9v4H6v8H2z" fill="currentColor"/>"#,
};

const ASKS: [((u32, f32), Facing); 3] = [((18, 18.0), Facing::Upright), ((18, 18.0), Facing::Mirrored), ((17, 16.5), Facing::Upright)];

/// Each of [`ASKS`]' slots as the atlas holds it, border included, in the order asked.
fn slots(text: &mut TextSystem) -> Vec<Vec<u8>> {
    ASKS.iter().map(|&(size, facing)| {
        let before = text.atlas.icons.len();
        assert!(text.icon_quad_sized(&ICON, size, [0.0, 0.0], facing).is_some());
        assert_eq!(text.atlas.icons.len(), before + 1, "each ask is an atlas entry of its own");
        let short = ((size.0 as f32 - size.1) * 64.0).round() as u32;
        let key = super::super::IconKey { icon: IconCacheKey::Static(&ICON as *const Icon as usize), size: size.0 | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31), stroke_scale: crate::icon::stroke_scale::DEFAULT_STROKE_SCALE_Q };
        let g = text.atlas.icons[&key].expect("placed");
        let page = text.atlas.page_data(usize::from(g.page)).expect("its page");
        (0..u32::from(g.h)).flat_map(|row| {
            let at = ((u32::from(g.y) + row) * ATLAS_SIZE + u32::from(g.x)) as usize;
            page[at..at + usize::from(g.w)].iter().copied()
        }).collect()
    }).collect()
}

/// The icons a launch drew are in what it saves, and the next launch's atlas holds the same
/// texels for them: upright, mirrored and at a fractional size.
#[test]
fn a_saved_icon_is_placed_texel_for_texel() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    assert_ne!(drawn[0], drawn[1], "the mirrored drawing differs, or the test proves nothing about facing");
    let cache = decode(&first.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    assert_eq!(cache.len(), ASKS.len());
    let mut second = TextSystem::default();
    second.masks.offered = Some(Arc::new(cache));
    assert_eq!(slots(&mut second), drawn);
    // And what the second launch saves still holds them (they are its masks in use).
    let again = decode(&second.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    assert_eq!(again.len(), ASKS.len());
}

/// The texels come from the cache, not from a second drawing: a cache whose bytes are changed
/// shows through.
#[test]
fn a_cached_icon_is_not_drawn_again() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    let mut cache = decode(&first.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    cache.data.fill(0x5a);
    let mut second = TextSystem::default();
    second.masks.offered = Some(Arc::new(cache));
    let placed = slots(&mut second);
    for (placed, drawn) in placed.iter().zip(&drawn) {
        assert_eq!(placed.len(), drawn.len());
        assert_eq!(placed.iter().filter(|&&t| t == 0x5a).count(), placed.len() - border(placed.len()));
    }
}

/// Texels in a square slot's one-texel border.
fn border(texels: usize) -> usize {
    let side = texels.isqrt();
    4 * side - 4
}

/// Another build's cache (another link stamp) is no cache, and an icon whose saved mask is of
/// another canvas is drawn afresh.
#[test]
fn another_builds_icons_are_drawn_afresh() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    let bytes = first.mask_snapshot(7).encode();
    assert!(decode(&bytes, Some(8)).is_none());
    let mut cache = decode(&bytes, Some(7)).expect("this build's cache");
    cache.data.fill(0x5a);
    for entry in cache.entries.values_mut() { entry.w -= 1; }
    let mut second = TextSystem::default();
    second.masks.offered = Some(Arc::new(cache));
    assert_eq!(slots(&mut second), drawn);
}

#[test]
fn saved_icons_keep_distinct_stroke_scales_apart() {
    static STROKED: Icon = Icon {
        name: "stroked-line",
        view: 24.0,
        body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="butt"/>"#,
    };
    let read_slot = |text: &mut TextSystem, scale: f32| -> Vec<u8> {
        let q = text.icon_quad_sized_scaled(&STROKED, (24, 24.0), [0.0, 0.0], Facing::Upright, scale).expect("placed");
        let (scale_q, _) = crate::icon::stroke_scale::quantize(scale);
        let key = super::super::IconKey { icon: IconCacheKey::Static(&STROKED as *const Icon as usize), size: 24, stroke_scale: scale_q };
        let g = text.atlas.icons[&key].expect("entry");
        let page = text.atlas.page_data(usize::from(g.page)).expect("page");
        let _ = q;
        (0..u32::from(g.h)).flat_map(|row| {
            let at = ((u32::from(g.y) + row) * ATLAS_SIZE + u32::from(g.x)) as usize;
            page[at..at + usize::from(g.w)].iter().copied()
        }).collect()
    };

    let mut first = TextSystem::default();
    let half = read_slot(&mut first, 0.5);
    let two = read_slot(&mut first, 2.0);
    assert_ne!(half, two);

    let cache = decode(&first.mask_snapshot(9).encode(), Some(9)).expect("cache");
    assert_eq!(cache.len(), 2);

    let mut second = TextSystem::default();
    second.masks.offered = Some(Arc::new(cache));
    assert_eq!(read_slot(&mut second, 0.5), half);
    assert_eq!(read_slot(&mut second, 2.0), two);
}

/// A cache file made of `count` table entries and `data` bytes, under a build's stamp.
fn cache_bytes(stamp: u64, count: u32, table: &[u8], data: &[u8]) -> Vec<u8> {
    let mut b = MAGIC.to_vec();
    b.extend_from_slice(&FORMAT.to_le_bytes());
    b.extend_from_slice(&stamp.to_le_bytes());
    b.extend_from_slice(&count.to_le_bytes());
    b.extend_from_slice(table);
    b.extend_from_slice(data);
    b
}

#[test]
fn a_cache_entry_larger_than_the_file_is_no_cache() {
    let mut entry = [0u8; ENTRY_BYTES];
    entry[KEY_BYTES..KEY_BYTES + 4].copy_from_slice(&0x3fff_ffffu32.to_le_bytes()); // width
    entry[KEY_BYTES + 4..KEY_BYTES + 8].copy_from_slice(&u32::MAX.to_le_bytes()); // height
    let bytes = cache_bytes(7, 1, &entry, &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "w * h overflows the texel count");
}

#[test]
fn a_cache_entry_count_larger_than_the_file_is_no_cache() {
    let bytes = cache_bytes(7, u32::MAX, &[0u8; ENTRY_BYTES], &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "the table would run past the bytes");
}

#[test]
fn a_cache_mask_bigger_than_an_atlas_page_is_no_cache() {
    let mut entry = [0u8; ENTRY_BYTES];
    entry[KEY_BYTES..KEY_BYTES + 4].copy_from_slice(&65_536u32.to_le_bytes()); // width
    entry[KEY_BYTES + 4..KEY_BYTES + 8].copy_from_slice(&65_536u32.to_le_bytes()); // height
    let bytes = cache_bytes(7, 1, &entry, &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "no mask is larger than a page");
}

#[test]
fn blank_entries_count_toward_snapshot_budget() {
    let icons: Vec<(StableKey, Item)> = (0..25_000u32)
        .map(|i| {
            let key = StableKey {
                font: ICON_FONT,
                index: 0,
                glyph: i,
                size: 16,
                coords: u64::from(i),
                dilation: 0,
                subpx: 0,
                subpy: 0,
                apple: 0,
                skew: 0,
                bold: false,
                color: false,
            };
            (key, Item::Blank)
        })
        .collect();
    let snap = Snapshot {
        stamp: 11,
        items: Vec::new(),
        icons,
        fills: Vec::new(),
        store: None,
        fonts: FxHashMap::default(),
        earlier: None,
    };
    let encoded = snap.encode();
    let header_bytes = MAGIC.len() + 16;
    assert!(
        encoded.len() <= header_bytes + BUDGET,
        "blank entries pushed encoded snapshot ({}) past header + BUDGET ({})",
        encoded.len(),
        header_bytes + BUDGET,
    );
    let cache = decode(&encoded, Some(11)).expect("valid bounded cache");
    assert_eq!(cache.len(), BUDGET / ENTRY_BYTES);
}

/// Global `OFFERED` and per-`TextSystem` boot snapshots drop once startup settles (`Saving::Written`
/// or idle `rest()`), while multi-window burst launches share the snapshot before settling and
/// later windows still rasterize cleanly after release.
#[test]
fn offered_mask_cache_releases_after_settle_and_rest() {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let mut source = TextSystem::default();
    let drawn = slots(&mut source);
    let encoded = source.mask_snapshot(13).encode();
    let decoded = decode(&encoded, Some(13)).expect("valid snapshot");
    assert_eq!(decoded.len(), ASKS.len());

    // Publish into global OFFERED and warm two burst-startup windows.
    set_offered(decoded);
    assert!(HAS_OFFERED.load(Ordering::Acquire));

    let mut win1 = TextSystem::default();
    let mut win2 = TextSystem::default();
    let _ = win1.mask_cache_frame(true);
    let _ = win2.mask_cache_frame(true);
    assert!(win1.masks.offered.is_some());
    assert!(win2.masks.offered.is_some());
    let weak = Arc::downgrade(win1.masks.offered.as_ref().expect("win1 offered"));

    // Soft trim_unused() before Writing completes keeps OFFERED alive for startup warming.
    win1.trim_unused();
    assert!(HAS_OFFERED.load(Ordering::Acquire));
    assert!(win1.masks.offered.is_some());

    // Once win1 finishes writing (done == true), trim_unused() advances Writing -> Written and
    // clears both win1.masks.offered and process-wide OFFERED.
    win1.masks.saving.writing(Arc::new(AtomicBool::new(true)), 1);
    win1.trim_unused();
    assert!(matches!(win1.masks.saving, Saving::Written { .. }));
    assert!(win1.masks.offered.is_none());
    assert!(!HAS_OFFERED.load(Ordering::Acquire));
    assert!(OFFERED.lock().unwrap_or_else(|e| e.into_inner()).is_none());

    // win2 releases its clone on rest() once OFFERED is gone, dropping the MaskCache allocation.
    win2.rest();
    assert!(win2.masks.offered.is_none());
    assert!(weak.upgrade().is_none(), "last Arc<MaskCache> must drop after rest()");

    // A later window opened post-boot starts cleanly with no offered snapshot and draws identically.
    let mut late = TextSystem::default();
    let _ = late.mask_cache_frame(true);
    assert!(late.masks.offered.is_none());
    assert_eq!(slots(&mut late), drawn);

    // Without a save sink / build stamp, idle rest() alone also releases OFFERED.
    let decoded2 = decode(&encoded, Some(13)).expect("valid snapshot");
    set_offered(decoded2);
    let mut win3 = TextSystem::default();
    let _ = win3.mask_cache_frame(true);
    let weak2 = Arc::downgrade(win3.masks.offered.as_ref().expect("win3 offered"));
    if SINK.get().is_none() || build_stamp().is_none() {
        win3.rest();
        assert!(win3.masks.offered.is_none());
        assert!(!HAS_OFFERED.load(Ordering::Acquire));
        assert!(weak2.upgrade().is_none());
    } else {
        clear_offered();
        win3.rest();
    }
}
