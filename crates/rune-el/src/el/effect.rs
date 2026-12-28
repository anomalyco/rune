//! Effect slots (`El::effect`): places in the painter stream a compositor paints into.
use crate::{Color, El};

/// Fallback fill and border painted in an effect slot's place when no GPU compositor can run
/// (`El::effect_fallback`, `El::effect_fallback_border`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct EffectFallback {
    /// Straight linear fallback fill colour (`Color::TRANSPARENT` draws no fill).
    pub fill: Color,
    /// Fallback border width in points (`0.0` draws no border).
    pub border_width: f32,
    /// Straight linear fallback border colour (`Color::TRANSPARENT` draws no border).
    pub border_color: Color,
}

/// An effect slot's settings (`El::effect` and its builders).
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct EffectSlot {
    /// Points past the rect the compositor may paint (`El::effect_bleed`).
    pub bleed: f32,
    /// Asks for a backdrop copy (`El::effect_backdrop`).
    pub backdrop: bool,
    /// Bounds the backdrop copy and draw scissor to the slot's clipped screen-space rect + bleed
    /// (or explicit `backdrop_rect` when set) (`El::effect_backdrop_bounded`).
    pub backdrop_bounded: bool,
    /// Opts a bounded backdrop slot into disjoint-batch pass-split coalescing
    /// (`El::effect_backdrop_coalesce`).
    pub backdrop_coalesce: bool,
    /// The compositor applies `EffectSite::opacity` itself (`El::effect_applies_opacity`).
    pub applies_opacity: bool,
    /// Optional explicit element-local point bbox `[x, y, width, height]` for bounded backdrop
    /// copies (`El::effect_backdrop_rect`).
    pub backdrop_rect: Option<[f32; 4]>,
    /// The app's payload (`El::effect_data`).
    pub data: [f32; 4],
    /// Optional fallback paint for CPU painters that cannot run `Compositor::render`.
    pub fallback: Option<EffectFallback>,
}

impl PartialEq for EffectSlot {
    // Bitwise, so a NaN-packed payload still lets a memoized row be reused.
    fn eq(&self, o: &Self) -> bool {
        self.bleed == o.bleed
            && self.backdrop == o.backdrop
            && self.backdrop_bounded == o.backdrop_bounded
            && self.backdrop_coalesce == o.backdrop_coalesce
            && self.applies_opacity == o.applies_opacity
            && self.backdrop_rect.map(|r| r.map(f32::to_bits))
                == o.backdrop_rect.map(|r| r.map(f32::to_bits))
            && self.data.map(f32::to_bits) == o.data.map(f32::to_bits)
            && self.fallback == o.fallback
    }
}

impl El {
    #[inline]
    fn effect_slot_mut(&mut self) -> &mut EffectSlot {
        rune_core::render_used::mark_layer_effects();
        self.vis.cold_mut().effect.get_or_insert_with(EffectSlot::default)
    }

    /// Makes this element an effect slot for a compositor, tagged `mark`. It draws nothing
    /// itself but keeps its place in the painter stream with its rect, clip, rounded clip and
    /// enclosing isolated layer (opacity, blur, dissolve), so a compositor can paint its own
    /// pass there. See `Renderer::draw_with` and the pattern on `compose::Compositor`.
    ///
    /// The hook gets the slot as an `EffectSite`: `mark` says which slot it is and `data`
    /// carries [`Self::effect_data`]. Give each slot that can be on screen at once its own mark,
    /// such as one per page, so an outgoing slot and its replacement keep separate resources:
    ///
    /// ```
    /// # use rune::{Transition, effect};
    /// # const HUD_BASE: u32 = 100;
    /// # struct Page { id: u32, wave_id: u32, phase: f32 }
    /// # let page = Page { id: 1, wave_id: 2, phase: 0.5 };
    /// # let _ =
    /// effect(HUD_BASE + page.id).effect_data([page.wave_id as f32, page.phase, 0.0, 0.0])
    ///     .key(page.id.to_string()).transition(Transition::opacity())
    /// # ;
    /// ```
    ///
    /// The slot is where the element is presented: `El::scale`, `El::offset`, `live_scale`,
    /// and a transition's scale and offset while it enters or leaves move and scale its rect,
    /// and set `EffectSite::scale` (device pixels per point). A partial opacity, including an
    /// enter or exit fade, puts the slot in its own isolated layer that applies it. Rotation is
    /// not in the slot's record: under `El::rotate` the slot draws upright inside a turned
    /// isolated layer (`EffectSite::in_layer`), and Rune turns what the hook painted.
    pub fn effect(mut self, mark: u32) -> Self {
        if mark != 0 || self.vis.cold.mark != 0 {
            self.vis.cold_mut().mark = mark;
        }
        self.effect_slot_mut();
        self
    }
    /// Points past the rect an effect slot may paint (a glow's reach). Grows the bounds of an
    /// enclosing isolated layer; the clip still applies.
    pub fn effect_bleed(mut self, pt: f32) -> Self {
        self.effect_slot_mut().bleed = pt.max(0.0);
        self
    }
    /// Request a backdrop copy up to this effect slot (`EffectSite::backdrop`) when drawn with
    /// `Renderer::draw_with`, `Renderer::draw_with_backdrop`, or `Renderer::encode_layers_with`.
    /// Ordinary slots (`false`, the default) stay inside the open render pass with no copy.
    /// A target without `COPY_SRC` usage can't be copied: the slot draws in the open pass with `backdrop == None`.
    ///
    /// Inside an isolated layer — including a fading ancestor (`opacity < 1`, such as an ancestor
    /// playing the default enter/exit fade), `El::group_opacity`, `El::blur`, `El::rotate`, or
    /// `El::cutout_circle` — the backdrop is what that layer has drawn so far, not the window
    /// behind it (matching CSS's Backdrop Root and [`El::backdrop_blur`](Self::backdrop_blur)).
    /// A self-fading slot also isolates into its own layer by default unless
    /// [`El::effect_applies_opacity(true)`](Self::effect_applies_opacity) is set.
    pub fn effect_backdrop(mut self, on: bool) -> Self {
        self.effect_slot_mut().backdrop = on;
        self
    }
    /// Bounds an [`El::effect_backdrop(true)`](Self::effect_backdrop) copy — and the slot's
    /// `EffectPhase::Draw` scissor (`EffectSite::scissor`) — to the slot's clipped screen-space
    /// rectangle plus [`Self::effect_bleed`] (or [`Self::effect_backdrop_rect`] when set).
    ///
    /// Default is `false`: `El::effect_backdrop(true)` keeps copying the full render target and
    /// leaves `EffectSite::scissor` at the slot's clip rectangle so shaders that sample outside
    /// their own bounds (such as frosted glass or lens distortion) keep working unchanged.
    /// Opt in when a slot only reads backdrop texels within its own clipped rect + bleed.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_backdrop_bounded(mut self, bounded: bool) -> Self {
        self.effect_slot_mut().backdrop_bounded = bounded;
        self
    }
    /// Sets an explicit element-local point bounding box `[x, y, width, height]` for a bounded
    /// backdrop copy (for example, a canvas-wide compositor slot that only reads and paints a
    /// smaller sub-region). Automatically enables [`Self::effect_backdrop_bounded(true)`](Self::effect_backdrop_bounded)
    /// when `rect` is finite; non-finite rectangles clear the explicit rect.
    /// Negative widths or heights clamp to `0.0`.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_backdrop_rect(mut self, rect: [f32; 4]) -> Self {
        let slot = self.effect_slot_mut();
        if rect.iter().all(|v| v.is_finite()) {
            slot.backdrop_rect = Some([rect[0], rect[1], rect[2].max(0.0), rect[3].max(0.0)]);
            slot.backdrop_bounded = true;
        } else {
            slot.backdrop_rect = None;
        }
        self
    }
    /// Opts a bounded [`El::effect_backdrop(true)`](Self::effect_backdrop) slot into disjoint-batch
    /// pass-split coalescing with adjacent opted-in bounded slots in the same render pass.
    ///
    /// Consecutive opted-in bounded slots whose clipped copy rects are pairwise disjoint — and
    /// whose intervening draws do not write into any batch member's rect — share one render-pass
    /// split, running all `EffectPhase::Backdrop(encoder)` hooks before each member's scissored
    /// `EffectPhase::Draw(pass)` in painter order. Ignored unless [`Self::effect_backdrop_bounded(true)`](Self::effect_backdrop_bounded)
    /// (or [`Self::effect_backdrop_rect`]) is also enabled.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_backdrop_coalesce(mut self, coalesce: bool) -> Self {
        self.effect_slot_mut().backdrop_coalesce = coalesce;
        self
    }
    /// Tell Rune that this effect slot's compositor applies `EffectSite::opacity` (and
    /// `compose::EffectSlot::opacity`) itself, instead of relying on Rune to wrap a self-fading
    /// slot in an isolated layer.
    ///
    /// Default is `false`: a slot whose own opacity is below `1.0` (including an enter or exit
    /// fade or `El::dim`) is isolated in its own offscreen layer (`Renderer::layer_format`) so Rune applies the opacity
    /// automatically (`EffectSite::opacity` stays `1.0`). When `true`, the slot's own opacity
    /// fade skips that isolation and passes the opacity on `EffectSite::opacity` and
    /// `compose::EffectSlot::opacity`. Combined with [`El::effect_backdrop(true)`](Self::effect_backdrop),
    /// the slot is emitted ahead of the element's own opacity-only layer (and ahead of its own
    /// fill, border and shadows, punching an outer-shadow hole like [`El::backdrop_blur`](Self::backdrop_blur)),
    /// so glass surfaces keep sampling the real backdrop throughout enter and exit fades while
    /// fading ancestors still form Backdrop Roots.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_applies_opacity(mut self, on: bool) -> Self {
        self.effect_slot_mut().applies_opacity = on;
        self
    }
    /// Four floats this effect slot hands its compositor as `EffectSite::data`, such as which
    /// snapshot of data to draw, a seed or a phase. They travel bit for bit in the slot's
    /// record, so `f32::from_bits` round-trips a 32-bit id. A removed element keeps the payload
    /// it was last built with through its exit transition, with no bookkeeping in the app.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_data(mut self, data: [f32; 4]) -> Self {
        self.effect_slot_mut().data = data;
        self
    }
    /// Bind one lane (`0..4`) of [`Self::effect_data`] directly to a latest-wins
    /// [`Live`](crate::Live) value, smoothed [`Live::smooth`](crate::Live::smooth) binding, or
    /// [`Tween`](crate::Tween) without rebuilding or laying out the view.
    ///
    /// Overrides `data[lane]` while bound; the other lanes keep what [`Self::effect_data`] set,
    /// regardless of call order. Binding the same lane again replaces the earlier binding.
    /// Changes repaint the slot without running the view or layout, and `EffectSite::data`
    /// carries the presented value, including in drag previews and while the slot exits.
    /// Non-finite values normalize to `0.0`. Lanes `>= 4` trigger a `debug_assert!` in debug
    /// builds and are ignored in release builds. Makes the element an effect slot if it isn't one
    /// yet (tag 0 unless `El::effect` sets one).
    #[track_caller]
    pub fn live_effect_data(
        self,
        lane: usize,
        value: impl Into<crate::live::Binding<f32>>,
    ) -> Self {
        self.live_effect_data_inner(lane, value.into())
    }
    #[track_caller]
    fn live_effect_data_inner(mut self, lane: usize, value: crate::live::Binding<f32>) -> Self {
        self.effect_slot_mut();
        debug_assert!(lane < 4, "El::live_effect_data lane {lane} out of range (expected 0..4)");
        if lane < 4 {
            self.bind_live(crate::live::Bound::new(
                value,
                crate::live::Property::EffectData(lane as u8),
            ));
        }
        self
    }
    /// Sets the fallback fill painted in this effect slot's place whenever a renderer cannot run
    /// a GPU compositor — including the web CPU 2D canvas (browsers without WebGPU or hardware
    /// WebGL2), degraded CPU-first frames while the GPU starts up, CPU overlays, and
    /// `Tx::capture_subtree`. The fallback honours the slot's rect, corner radii (including
    /// `El::continuous_corners`), horizontal `El::slant`, clip, rounded clip, soft edge fade,
    /// and opacity (including `El::effect_applies_opacity`).
    ///
    /// Ignored on the GPU path (`Renderer::draw` / `Renderer::draw_with`), so transparent areas
    /// of a compositor's shader output never show the fallback underneath. When a compositor is
    /// registered under CPU-first startup, the slot still reports `NeedsGpu::Effect` so hardware
    /// GPU hand-over proceeds and replaces the fallback once ready.
    ///
    /// Combine with [`Self::effect_fallback_border`] to also stroke a fallback border.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    ///
    /// ```
    /// use rune::{Color, effect, oklch};
    /// const BUTTON_FX: u32 = 1;
    /// let slot = effect(BUTTON_FX)
    ///     .radius(12.0)
    ///     .effect_fallback(oklch(0.55, 0.2, 260.0))
    ///     .effect_fallback_border(1.0, Color::WHITE.alpha(0.25));
    /// # let _ = slot;
    /// ```
    pub fn effect_fallback(mut self, fill: Color) -> Self {
        let slot = self.effect_slot_mut();
        slot.fallback.get_or_insert_with(EffectFallback::default).fill = fill;
        self
    }
    /// Sets the fallback border (`width` in points, snapped to device pixels like [`Self::border`])
    /// painted in this effect slot's place whenever a renderer cannot run a GPU compositor. May be
    /// used alone (transparent fill) or chained with [`Self::effect_fallback`] in either order.
    /// Ignored on the GPU path. Non-finite or negative widths clamp to `0.0`.
    /// Makes the element an effect slot if it isn't one yet (tag 0 unless `El::effect` sets one).
    pub fn effect_fallback_border(mut self, width: f32, color: Color) -> Self {
        let slot = self.effect_slot_mut();
        let fb = slot.fallback.get_or_insert_with(EffectFallback::default);
        fb.border_width = if width.is_finite() { width.max(0.0) } else { 0.0 };
        fb.border_color = color;
        self
    }
    /// Applies a non-generic effect decorator (`fn(El) -> El`) to this element without generic
    /// monomorphization, so lazily loaded GPU effect modules can configure `El::effect` slots,
    /// data payloads, shaders, or fallbacks through a plain function pointer.
    #[inline]
    pub fn fx_dyn(self, f: fn(El) -> El) -> El {
        f(self)
    }
}
