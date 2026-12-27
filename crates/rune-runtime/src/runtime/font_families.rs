//! Switching the families behind the sans and mono slots while the app runs.

use super::*;

impl RuntimeCore {
    /// Put `sans` and `mono` behind the `Family::Sans` and `Family::Mono` slots, as
    /// `Tx::set_font_families` does from a handler. Every runtime on this thread follows on its
    /// next frame (all of an app's windows and overlays), and windows opened later start in
    /// them. This one drops what it shaped and measured in the old families now. Asking for the
    /// families it already has costs nothing.
    pub fn set_font_families(&mut self, sans: &str, mono: &str) {
        crate::text::choose_families(sans, mono);
        self.follow_font_families();
    }

    /// Registers font bytes (TTF, OTF, TTC, or variable font) into the process-wide font
    /// collection at runtime, returning the registered family names in registration order, as
    /// `Tx::add_font` does from a handler. When new faces are added, this runtime invalidates its
    /// shaped layouts, memoized subtrees, and layout measurements immediately; every other window
    /// and overlay follows on its next frame, and `rune::text::measure` follows immediately.
    ///
    /// Empty slices, blobs larger than 64 MiB, and unrecognised font data return an empty list
    /// without invalidating anything. Registering bytes that are already registered returns their
    /// family names without duplicating data or invalidating caches.
    pub fn add_font(&mut self, bytes: impl Into<std::sync::Arc<[u8]>>) -> Vec<String> {
        let (families, added) = crate::text::full_faces::add_font_checked(bytes.into());
        if added {
            self.follow_font_families();
        }
        families
    }

    /// Registers static embedded font bytes (`&'static [u8]`) into the process-wide font
    /// collection at runtime with zero heap copy for raw SFNT (TTF, OTF, TTC, or variable font)
    /// slices, returning the registered family names in registration order, as
    /// [`Tx::add_static_font`](crate::Tx::add_static_font) does from a handler.
    pub fn add_static_font(&mut self, bytes: &'static [u8]) -> Vec<String> {
        let (families, added) = crate::text::full_faces::add_static_font_checked(bytes);
        if added {
            self.follow_font_families();
        }
        families
    }

    /// Like [`Self::add_font`], applying a [`FontFace`](crate::text::FontFace) descriptor such as
    /// CSS `@font-face { unicode-range }`.
    pub fn add_font_with(
        &mut self,
        bytes: impl Into<std::sync::Arc<[u8]>>,
        face: crate::text::FontFace,
    ) -> Vec<String> {
        let (families, added) = crate::text::full_faces::add_font_with_checked(bytes.into(), face);
        if added {
            self.follow_font_families();
        }
        families
    }

    /// Zero-copy static-slice counterpart of [`Self::add_font_with`].
    pub fn add_static_font_with(
        &mut self,
        bytes: &'static [u8],
        face: crate::text::FontFace,
    ) -> Vec<String> {
        let (families, added) = crate::text::full_faces::add_static_font_with_checked(bytes, face);
        if added {
            self.follow_font_families();
        }
        families
    }

    /// Sets or clears the opt-in preferred emoji font family across every runtime on this thread
    /// (and windows opened later), as `Tx::set_emoji_family` does from a handler. Passing `None`
    /// or an empty string restores default system emoji fallback. Asking for the value already
    /// active costs nothing.
    pub fn set_emoji_family(&mut self, family: Option<&str>) {
        crate::text::choose_emoji_family(family);
        self.follow_font_families();
    }

    /// The sans and mono slots' families.
    pub fn font_families(&self) -> (&str, &str) {
        self.text.families()
    }

    /// The opt-in preferred emoji font family, or `None` when using default emoji fallback.
    pub fn emoji_family(&self) -> Option<&str> {
        self.text.emoji_family()
    }

    /// Sets or clears a per-script fallback font family across every runtime on this thread.
    pub fn set_script_fallback(&mut self, script: impl Into<crate::ScriptTag>, family: Option<&str>) {
        crate::text::choose_script_fallback(script.into(), family);
        self.follow_font_families();
    }

    /// Replaces the per-script fallback map across every runtime on this thread.
    #[doc(hidden)] pub fn set_script_fallback_map(&mut self, map: crate::text::ScriptFallbackMap) {
        crate::text::choose_script_fallbacks(map);
        self.follow_font_families();
    }

    /// Registered fallback family names for ISO 15924 `script` (empty slice when none).
    pub fn script_fallback(&self, script: impl Into<crate::ScriptTag>) -> &[String] {
        self.text.script_fallback(script)
    }

    /// Sets (or clears when `css` parses to no features) the default OpenType features for
    /// `family` across every runtime on this thread.
    pub fn set_family_features(&mut self, family: impl AsRef<str>, css: impl AsRef<str>) {
        crate::text::choose_family_features(family.as_ref(), Some(css.as_ref()));
        self.follow_font_families();
    }

    /// Sets (or clears when `features` is empty) the default OpenType `(tag, value)` features for
    /// `family` across every runtime on this thread.
    pub fn set_family_feature_list(
        &mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) {
        let feats = crate::text::normalize_feature_list(features);
        crate::text::choose_family_feature_list(family.as_ref(), &feats);
        self.follow_font_families();
    }

    /// Clears any default OpenType features registered for `family` across every runtime on this
    /// thread.
    pub fn clear_family_features(&mut self, family: impl AsRef<str>) {
        crate::text::choose_family_feature_list(family.as_ref(), &[]);
        self.follow_font_families();
    }

    /// Replaces the per-family default OpenType feature map across every runtime on this thread.
    #[doc(hidden)] pub fn set_family_features_map(&mut self, map: crate::text::FamilyFeatureMap) {
        crate::text::choose_all_family_features(map);
        self.follow_font_families();
    }

    /// Registered default OpenType `(tag, value)` features for `family` on this runtime (empty
    /// slice when none).
    pub fn family_features(&self, family: impl AsRef<str>) -> &[([u8; 4], u16)] {
        self.text.family_features(family)
    }

    /// Sets (or clears when `factor` is `1.0`, non-positive, or non-finite) the per-family size
    /// adjustment multiplier for `family` across every runtime on this thread.
    pub fn set_family_size_adjust(&mut self, family: impl AsRef<str>, factor: f32) {
        crate::text::choose_family_size_adjust(family.as_ref(), Some(factor));
        self.follow_font_families();
    }

    /// Clears any per-family size adjustment registered for `family` across every runtime on this
    /// thread.
    pub fn clear_family_size_adjust(&mut self, family: impl AsRef<str>) {
        crate::text::choose_family_size_adjust(family.as_ref(), None);
        self.follow_font_families();
    }

    /// Replaces the per-family size adjustment map across every runtime on this thread.
    #[doc(hidden)] pub fn set_family_size_adjust_map(&mut self, map: crate::text::FamilySizeAdjustMap) {
        crate::text::choose_all_family_size_adjust(map);
        self.follow_font_families();
    }

    /// Registered size adjustment multiplier for `family` on this runtime, or `None` when
    /// unadjusted (`1.0`).
    pub fn family_size_adjust(&self, family: impl AsRef<str>) -> Option<f32> {
        self.text.family_size_adjust(family)
    }

    /// Whether `tx` switches the families, changes the preferred emoji family, updates per-script
    /// fallbacks or per-family OpenType defaults, or registers new runtime font faces.
    #[doc(hidden)] pub fn changes_families(&self, tx: &Tx) -> bool {
        tx.cold().is_some_and(|cold| {
            cold.fonts_added
                || cold.font_families.as_ref().is_some_and(|(sans, mono)| self.text.families() != (sans.as_str(), mono.as_str()))
                || cold.emoji_family.as_ref().is_some_and(|emoji| self.text.emoji_family() != emoji.as_deref())
                || cold.script_fallbacks.as_ref().is_some_and(|map| self.text.script_fallbacks_map() != map)
                || !cold.script_fallback_updates.is_empty()
                || !cold.family_feature_updates.is_empty()
                || !cold.family_size_adjust_updates.is_empty()
        })
    }

    /// Enables non-blocking background system fallback font loading for this live runtime,
    /// waking it through its live wake lane when uncached fallback faces arrive. Headless
    /// runtimes, snapshot captures, and tests never call this so layout stays synchronous and
    /// deterministic.
    #[doc(hidden)] pub fn enable_async_system_fallbacks(&mut self) {
        let wake = self.frame.live.waker().clone();
        let notify = wake.clone();
        self.text.set_async_fallback_waker(Some(std::sync::Arc::new(move || notify.notify())));
        if self.text.async_fallbacks_ready() {
            wake.notify();
        }
    }

    /// Whether `self.text.text_epoch()` has moved past the epoch that laid out the committed
    /// tree (for example after synchronous cached fallback registration, `set_language`, or direct
    /// font updates on `TextSystem`).
    /// Invalidates cached text layouts, memos, and Taffy leaf measurements after an external
    /// [`TextMeasurer`](crate::text::TextMeasurer)'s metrics change (for example cell size or
    /// zoom), scheduling a fresh layout pass on the next frame.
    pub fn invalidate_text_measurements(&mut self) {
        self.text.invalidate_measurements();
        let _ = self.text.take_measured_unresolved_fallback();
        self.commit.clear_memo(&mut self.tree, &mut self.scene);
        self.commit.layout.mark_all_dirty();
        self.commit.dirty = true;
        self.commit.relayout = true;
    }

    #[inline]
    #[doc(hidden)] pub fn text_epoch_behind(&self) -> bool {
        self.commit.commits > 0 && self.commit.text_epoch != self.text.text_epoch()
    }

    /// Takes up runtime-added faces (including a web app's fetched faces), explicit family or
    /// feature changes, and arrived async system fallback faces since this runtime last looked.
    ///
    /// Explicit `faces || chosen` updates set `commit.dirty = true` so the next commit runs
    /// `view()` in addition to clearing memos, dirtying Taffy measurements, and scheduling
    /// `commit.relayout = true`. Arrived async system fallbacks also set `commit.dirty = true`
    /// when a lent view/setup measurement observed an unresolved fallback (so view-computed sizes
    /// such as Markdown table columns rebuild instead of keeping placeholder widths); otherwise
    /// they clear memos, dirty Taffy measurements, and schedule `commit.relayout = true` without
    /// dirtying `commit.dirty`: the presented tree keeps its `text_layout`s intact for pre-commit
    /// reads (`Tx::read_elements`, input, a11y, flights), an idle arrival frame commits via
    /// `CommitKind::Relayout` without rebuilding `view()` or re-allocating composing editor
    /// buffers, and `settle_layout_reads` still re-runs `view()` in Pass 2 if a read layout box
    /// moved. Returns `true` when a new frame should be requested (at most once per uncommitted
    /// `text_epoch`, keeping `commit.relayout` set for covered or hidden windows).
    #[doc(hidden)] pub fn follow_font_families(&mut self) -> bool {
        let faces = self.text.follow_full_faces();
        let chosen = self.text.follow_chosen();
        let fallbacks = self.text.follow_async_fallbacks();
        if faces || chosen || fallbacks {
            let measured_unresolved = self.text.take_measured_unresolved_fallback();
            self.commit.clear_memo(&mut self.tree, &mut self.scene);
            self.commit.layout.mark_all_dirty();
            self.commit.dirty |= faces || chosen || (fallbacks && measured_unresolved);
            self.commit.relayout = true;
            return true;
        }
        if self.text_epoch_behind() {
            let newly_dirty = self.text.take_measured_unresolved_fallback();
            if newly_dirty {
                self.commit.clear_memo(&mut self.tree, &mut self.scene);
                self.commit.layout.mark_all_dirty();
                self.commit.dirty = true;
            }
            self.commit.relayout = true;
            let epoch = self.text.text_epoch();
            return std::mem::replace(&mut self.commit.asked_text_epoch, epoch) != epoch
                || newly_dirty;
        }
        false
    }
}
