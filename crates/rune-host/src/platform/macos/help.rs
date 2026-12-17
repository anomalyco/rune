//! `El::help` as AppKit's own tooltips. Each help element's visible rect is a tooltip rect on
//! winit's (flipped, point-sized) content view, so AppKit owns the delay, look, placement and
//! hiding, as for SwiftUI's `.help`. Rects are snapped to device pixels and synced one by one:
//! only a region that moved or changed text is removed and added again, so scrolling a list
//! doesn't restart a still toolbar button's tooltip. A tooltip's owner is its text: AppKit
//! shows the owner's `description` when it doesn't answer
//! `view:stringForToolTip:point:userData:`, and an `NSString` describes itself.
use rune_objc::app_kit::NSView;
use rune_objc::{NSPoint, NSRect, NSSize, NSString, Retained, msg_send};
use rune_core::fx::FxHashMap;

#[doc(hidden)] pub struct Region {
    rect: [f32; 4],
    text: String,
    tag: isize,
    /// AppKit doesn't retain tooltip owners: each lives here until its rect is removed.
    _owner: NSString,
}

#[derive(Default)]
#[doc(hidden)] pub struct NativeHelp {
    regions: Vec<Region>,
    view: Option<Retained<NSView>>,
}

/// Hashable key for a non-NaN snapped rect, canonicalizing `-0.0` to `+0.0` so key equality
/// matches `f32` equality.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct RectKey([u32; 4]);

impl RectKey {
    fn of(r: [f32; 4]) -> Option<Self> {
        if r.iter().any(|v| v.is_nan()) {
            return None;
        }
        Some(Self(r.map(|v| if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() })))
    }
}

/// `r` (view points, x0 y0 x1 y1) converted by `zoom` to window points and snapped to the device
/// pixel grid at `scale`.
fn snap_zoomed(r: [f32; 4], zoom: f32, scale: f32) -> [f32; 4] {
    if zoom == 1.0 {
        r.map(|v| (v * scale).round() / scale)
    } else {
        r.map(|v| (v * zoom * scale).round() / scale)
    }
}

/// `r` (window points, x0 y0 x1 y1) on the device pixel grid at `scale`.
#[cfg(any(test, feature = "test-hooks"))]
fn snap(r: [f32; 4], scale: f32) -> [f32; 4] {
    snap_zoomed(r, 1.0, scale)
}

/// Zero-allocation exact check that registered `have` regions already match `regions` (after
/// `zoom`, device-pixel snapping, and empty-rect filtering) in paint order.
fn matches_in_order<'a>(
    have: impl Iterator<Item = ([f32; 4], &'a str)>,
    regions: &[([f32; 4], String)],
    zoom: f32,
    scale: f32,
) -> bool {
    let mut iter = regions
        .iter()
        .map(|(r, t)| (snap_zoomed(*r, zoom, scale), t.as_str()))
        .filter(|(r, _)| r[2] > r[0] && r[3] > r[1]);
    for (rect, text) in have {
        let Some((r, t)) = iter.next() else { return false };
        if rect != r || text != t {
            return false;
        }
    }
    iter.next().is_none()
}

/// Matches each registered region in `have` to a distinct index in `want` in `O(H)` expected
/// time using an intrusive linked-list bucket map (zero per-key heap allocations). Duplicate
/// `(rect, text)` entries match in ascending `want` index order.
fn match_regions<'a>(
    have: impl ExactSizeIterator<Item = ([f32; 4], &'a str)>,
    want: &[([f32; 4], &'a str)],
) -> (Vec<Option<usize>>, usize) {
    let have_len = have.len();
    let mut matched = vec![None; have_len];
    if have_len == 0 || want.is_empty() {
        return (matched, 0);
    }
    let mut heads: FxHashMap<(RectKey, &'a str), usize> =
        FxHashMap::with_capacity_and_hasher(want.len(), Default::default());
    let mut next = vec![usize::MAX; want.len()];
    // Push in reverse so pops visit ascending `want` indices for duplicate regions.
    for (k, &(r, text)) in want.iter().enumerate().rev() {
        let Some(key) = RectKey::of(r) else { continue };
        if let Some(prev) = heads.insert((key, text), k) {
            next[k] = prev;
        }
    }
    let mut kept = 0usize;
    for (i, (r, text)) in have.enumerate() {
        let Some(key) = RectKey::of(r) else { continue };
        if let Some(head) = heads.get_mut(&(key, text))
            && *head != usize::MAX
        {
            let k = *head;
            *head = next[k];
            matched[i] = Some(k);
            kept += 1;
        }
    }
    (matched, kept)
}

/// Which registered regions `have` stay (true) and which wanted regions `want` they already
/// cover (true); the rest of `have` is removed and the rest of `want` added.
#[cfg(any(test, feature = "test-hooks"))]
fn diff(have: &[([f32; 4], &str)], want: &[([f32; 4], &str)]) -> (Vec<bool>, Vec<bool>) {
    let (matched, _) = match_regions(have.iter().copied(), want);
    let mut covered = vec![false; want.len()];
    let stays = matched
        .into_iter()
        .map(|slot| {
            if let Some(k) = slot {
                covered[k] = true;
                true
            } else {
                false
            }
        })
        .collect();
    (stays, covered)
}

impl NativeHelp {
    /// Registers `regions` (view points, x0 y0 x1 y1, scaled to window points by `zoom`) with
    /// `window`'s content view, adding and removing only the ones that changed since the last
    /// sync. Main thread.
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn sync(&mut self, window: &winit::window::Window, regions: &[([f32; 4], String)], zoom: f32) {
        let scale = window.scale_factor() as f32;
        if matches_in_order(self.regions.iter().map(|g| (g.rect, g.text.as_str())), regions, zoom, scale) {
            return;
        }
        let want: Vec<([f32; 4], &str)> = regions
            .iter()
            .map(|(r, t)| (snap_zoomed(*r, zoom, scale), t.as_str()))
            .filter(|(r, _)| r[2] > r[0] && r[3] > r[1])
            .collect();
        let (matched, kept_count) = match_regions(
            self.regions.iter().map(|g| (g.rect, g.text.as_str())),
            &want,
        );
        if kept_count == self.regions.len() && kept_count == want.len() {
            // Same multiset, only reordered: reorder `self.regions` into `want` order without
            // touching AppKit so the next frame hits the zero-allocation fast path.
            let mut ordered: Vec<Option<Region>> = (0..want.len()).map(|_| None).collect();
            for (g, slot) in std::mem::take(&mut self.regions).into_iter().zip(matched) {
                if let Some(k) = slot {
                    ordered[k] = Some(g);
                }
            }
            self.regions = ordered.into_iter().flatten().collect();
            return;
        }
        let Some(view) = super::geometry::rune_content_view(window) else { return };
        let mut ordered: Vec<Option<Region>> = (0..want.len()).map(|_| None).collect();
        for (g, slot) in std::mem::take(&mut self.regions).into_iter().zip(matched) {
            if let Some(k) = slot {
                ordered[k] = Some(g);
            } else {
                // SAFETY: an AppKit call on the main thread, before `g` drops the owner its tag names.
                unsafe { let _: () = msg_send![&view, removeToolTip: g.tag]; }
            }
        }
        for (k, (r, text)) in want.iter().enumerate() {
            if ordered[k].is_some() { continue; }
            let owner = NSString::from_str(text);
            let rect = NSRect::new(NSPoint::new(r[0] as f64, r[1] as f64), NSSize::new((r[2] - r[0]) as f64, (r[3] - r[1]) as f64));
            // SAFETY: an AppKit call on the main thread; `regions` keeps the owner alive until
            // its tag is removed.
            let tag: isize = unsafe { msg_send![&view, addToolTipRect: rect, owner: owner.as_objc_ptr(), userData: std::ptr::null_mut::<std::ffi::c_void>()] };
            ordered[k] = Some(Region { rect: *r, text: (*text).to_owned(), tag, _owner: owner });
        }
        self.regions = ordered.into_iter().flatten().collect();
        self.view = Some(view);
    }

    #[allow(unsafe_code)]
    fn clear(&mut self) {
        if let Some(view) = self.view.take() {
            // SAFETY: an AppKit call on the main thread, before the owners it names drop.
            unsafe { let _: () = msg_send![&view, removeAllToolTips]; }
        }
        self.regions.clear();
    }
}

impl Drop for NativeHelp {
    fn drop(&mut self) { self.clear(); }
}

#[cfg(test)]
mod tests {
    use super::{diff, matches_in_order, snap, snap_zoomed};

    #[test]
    fn only_changed_regions_are_replaced() {
        let toolbar = ([10.0, 4.0, 30.0, 24.0], "Copy");
        let row = |y: f32| ([0.0, y, 200.0, y + 20.0], "Open");
        // A list scrolled under a still toolbar button: the button's tooltip stays registered.
        let (stays, covered) = diff(&[toolbar, row(40.0)], &[toolbar, row(30.0)]);
        assert_eq!((stays, covered), (vec![true, false], vec![true, false]));
        // Two identical regions each keep one registration.
        let (stays, covered) = diff(&[toolbar, toolbar], &[toolbar]);
        assert_eq!((stays, covered), (vec![true, false], vec![true]));
        // Duplicate wanted regions match in ascending index order.
        let (stays, covered) = diff(&[toolbar], &[toolbar, toolbar]);
        assert_eq!((stays, covered), (vec![true], vec![true, false]));
        // Negative zero matches positive zero; NaN never matches.
        let neg_zero = ([-0.0, 4.0, 30.0, 24.0], "Zero");
        let pos_zero = ([0.0, 4.0, 30.0, 24.0], "Zero");
        assert_eq!(diff(&[neg_zero], &[pos_zero]), (vec![true], vec![true]));
        let nan = ([f32::NAN, 0.0, 10.0, 10.0], "Nan");
        assert_eq!(diff(&[nan], &[nan]), (vec![false], vec![false]));
        assert_eq!(snap([10.3, 4.74, 30.0, 24.2], 2.0), [10.5, 4.5, 30.0, 24.0], "rects snap to device pixels");
        assert_eq!(snap_zoomed([10.0, 4.0, 30.0, 24.0], 1.5, 2.0), [15.0, 6.0, 45.0, 36.0]);
    }

    #[test]
    fn diff_handles_large_sets_and_fast_path_checks_zoomed_order() {
        let have: Vec<_> = (0..500).map(|i| ([0.0, i as f32 * 20.0, 100.0, i as f32 * 20.0 + 18.0], "Row")).collect();
        let mut want = have.clone();
        want[250] = ([0.0, 9999.0, 100.0, 10017.0], "Moved");
        let (stays, covered) = diff(&have, &want);
        assert_eq!(stays.iter().filter(|&&s| !s).count(), 1);
        assert_eq!(covered.iter().filter(|&&c| !c).count(), 1);
        assert!(!stays[250] && !covered[250]);

        let raw = vec![
            ([10.0, 4.0, 30.0, 24.0], "Copy".to_owned()),
            ([0.0, 0.0, 0.0, 10.0], "Empty".to_owned()), // filtered out
        ];
        let snapped = [([15.0, 6.0, 45.0, 36.0], "Copy")];
        assert!(matches_in_order(snapped.iter().copied(), &raw, 1.5, 2.0));
        assert!(!matches_in_order(snapped.iter().copied(), &raw, 1.0, 2.0));
        assert!(!matches_in_order([([15.0, 6.0, 45.0, 36.0], "Paste")].into_iter(), &raw, 1.5, 2.0));
    }
}
