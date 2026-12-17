//! Explicit state machines, weight/style bitsets, and O(1) amortized span style lookup for
//! Windows direct-path `msyh*.ttc` and `segoeui*.ttf` fallback loading.

#[cfg(test)]
use std::path::PathBuf;

/// Weights of Windows' `Microsoft YaHei` font files (`msyh.ttc`, `msyhbd.ttc`, `msyhl.ttc`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MsyhWeights(pub(super) u8);

impl MsyhWeights {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const REGULAR: Self = Self(1 << 0);
    pub(crate) const BOLD: Self = Self(1 << 1);
    pub(crate) const LIGHT: Self = Self(1 << 2);

    /// Picks the `Microsoft YaHei` weight file DirectWrite selects for `weight`, matching
    /// `system_weight::nearest` over `[290.0, 400.0, 700.0]`.
    pub(crate) fn for_weight(weight: f32) -> Self {
        if !weight.is_finite() {
            Self::REGULAR
        } else if weight <= 345.0 {
            Self::LIGHT
        } else if weight >= 550.0 {
            Self::BOLD
        } else {
            Self::REGULAR
        }
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub(crate) const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Weight/style faces of Windows' `Segoe UI` font family (`segoeui*.ttf`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SegoeStyles(pub(super) u16);

impl SegoeStyles {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const REGULAR: Self = Self(1 << 0);
    pub(crate) const BOLD: Self = Self(1 << 1);
    pub(crate) const SEMIBOLD: Self = Self(1 << 2);
    pub(crate) const LIGHT: Self = Self(1 << 3);
    pub(crate) const SEMILIGHT: Self = Self(1 << 4);
    pub(crate) const ITALIC: Self = Self(1 << 5);
    pub(crate) const BOLD_ITALIC: Self = Self(1 << 6);
    pub(crate) const SEMIBOLD_ITALIC: Self = Self(1 << 7);
    pub(crate) const LIGHT_ITALIC: Self = Self(1 << 8);
    pub(crate) const SEMILIGHT_ITALIC: Self = Self(1 << 9);

    /// Picks the `Segoe UI` face file DirectWrite selects for `(weight, italic)`, matching
    /// `system_weight::nearest` over `[300.0, 350.0, 400.0, 600.0, 700.0]`.
    pub(crate) fn for_style(weight: f32, italic: bool) -> Self {
        let w = if weight.is_finite() { weight } else { 400.0 };
        match (w, italic) {
            (w, false) if w <= 325.0 => Self::LIGHT,
            (w, false) if w <= 375.0 => Self::SEMILIGHT,
            (w, false) if w < 500.0 => Self::REGULAR,
            (w, false) if w < 650.0 => Self::SEMIBOLD,
            (_, false) => Self::BOLD,
            (w, true) if w <= 325.0 => Self::LIGHT_ITALIC,
            (w, true) if w <= 375.0 => Self::SEMILIGHT_ITALIC,
            (w, true) if w < 500.0 => Self::ITALIC,
            (w, true) if w < 650.0 => Self::SEMIBOLD_ITALIC,
            (_, true) => Self::BOLD_ITALIC,
        }
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub(crate) const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub(crate) fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Explicit state machine for direct-path `msyh*.ttc` fallback loading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum MsyhState {
    #[default]
    Idle,
    Pending {
        loaded: MsyhWeights,
        used: bool,
        pending: MsyhWeights,
        held_back: bool,
    },
    Ready {
        loaded: MsyhWeights,
        used: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum MsyhEvent {
    Request(MsyhWeights),
    Enqueue(MsyhWeights),
    Complete {
        weights: MsyhWeights,
        registered_yahei: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum MsyhEffect {
    Load(MsyhWeights),
    HoldBack,
    AlreadyLoaded,
    Settled {
        newly_loaded: bool,
        relayout_held_back: bool,
    },
}

impl MsyhState {
    pub(in super::super) const fn used(self) -> bool {
        match self {
            Self::Idle => false,
            Self::Pending { used, .. } | Self::Ready { used, .. } => used,
        }
    }

    pub(in super::super) const fn known(self) -> MsyhWeights {
        match self {
            Self::Idle => MsyhWeights::NONE,
            Self::Pending { loaded, pending, .. } => loaded.union(pending),
            Self::Ready { loaded, .. } => loaded,
        }
    }

    pub(in super::super) fn clear_pending(&mut self, weights: MsyhWeights) {
        if weights.is_empty() {
            return;
        }
        if let Self::Pending { loaded, used, pending, .. } = self {
            *pending = pending.difference(weights);
            if pending.is_empty() {
                *self = if loaded.is_empty() && !*used {
                    Self::Idle
                } else {
                    Self::Ready { loaded: *loaded, used: *used }
                };
            }
        }
    }
}

pub(in super::super) fn step_msyh(state: &mut MsyhState, event: MsyhEvent) -> MsyhEffect {
    match event {
        MsyhEvent::Request(weights) => {
            let needed = weights.difference(state.known());
            if !needed.is_empty() {
                return MsyhEffect::Load(needed);
            }
            if let MsyhState::Pending { loaded, used, held_back, .. } = state
                && (!*used || !weights.difference(*loaded).is_empty())
            {
                *held_back = true;
                return MsyhEffect::HoldBack;
            }
            MsyhEffect::AlreadyLoaded
        }
        MsyhEvent::Enqueue(weights) => {
            match state {
                MsyhState::Idle => {
                    *state = MsyhState::Pending {
                        loaded: MsyhWeights::NONE,
                        used: false,
                        pending: weights,
                        held_back: false,
                    };
                }
                MsyhState::Ready { loaded, used } => {
                    *state = MsyhState::Pending {
                        loaded: *loaded,
                        used: *used,
                        pending: weights,
                        held_back: false,
                    };
                }
                MsyhState::Pending { pending, .. } => pending.insert(weights),
            }
            MsyhEffect::AlreadyLoaded
        }
        MsyhEvent::Complete { weights, registered_yahei } => match state {
            MsyhState::Idle => {
                *state = MsyhState::Ready { loaded: weights, used: registered_yahei };
                MsyhEffect::Settled {
                    newly_loaded: !weights.is_empty(),
                    relayout_held_back: false,
                }
            }
            MsyhState::Ready { loaded, used } => {
                let newly_loaded = !loaded.contains(weights);
                loaded.insert(weights);
                *used |= registered_yahei;
                MsyhEffect::Settled { newly_loaded, relayout_held_back: false }
            }
            MsyhState::Pending { loaded, used, pending, held_back } => {
                let newly_loaded = !loaded.contains(weights);
                loaded.insert(weights);
                *used |= registered_yahei;
                *pending = pending.difference(weights);
                if pending.is_empty() {
                    let relayout_held_back = *held_back;
                    *state = MsyhState::Ready { loaded: *loaded, used: *used };
                    MsyhEffect::Settled { newly_loaded, relayout_held_back }
                } else {
                    MsyhEffect::Settled { newly_loaded, relayout_held_back: false }
                }
            }
        },
    }
}

/// Explicit state machine for direct-path `segoeui*.ttf` (and pending `WINDOWS_TEXT_SYMBOLS`)
/// fallback loading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum SegoeState {
    #[default]
    Idle,
    Pending {
        loaded: SegoeStyles,
        pending: SegoeStyles,
        text_symbols_pending: bool,
        held_back: bool,
    },
    Ready {
        loaded: SegoeStyles,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum SegoeEvent {
    Request {
        styles: SegoeStyles,
        needs_text_symbols: bool,
        text_symbols_loaded: bool,
    },
    Enqueue {
        styles: SegoeStyles,
        with_text_symbols: bool,
    },
    Complete {
        styles: SegoeStyles,
        checked_text_symbols: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum SegoeEffect {
    Load {
        styles: SegoeStyles,
        allow_text_symbols: bool,
    },
    HoldBack,
    AlreadyLoaded,
    Settled {
        newly_loaded: bool,
        relayout_held_back: bool,
    },
}

impl SegoeState {
    pub(in super::super) const fn has_loaded(self) -> bool {
        !match self {
            Self::Idle => SegoeStyles::NONE,
            Self::Pending { loaded, .. } | Self::Ready { loaded } => loaded,
        }
        .is_empty()
    }

    pub(in super::super) const fn known(self) -> SegoeStyles {
        match self {
            Self::Idle => SegoeStyles::NONE,
            Self::Pending { loaded, pending, .. } => loaded.union(pending),
            Self::Ready { loaded } => loaded,
        }
    }

    pub(in super::super) const fn text_symbols_pending(self) -> bool {
        matches!(self, Self::Pending { text_symbols_pending: true, .. })
    }

    pub(in super::super) fn clear_pending(&mut self, styles: SegoeStyles, clear_text_symbols: bool) {
        if styles.is_empty() && !clear_text_symbols {
            return;
        }
        if let Self::Pending { loaded, pending, text_symbols_pending, .. } = self {
            *pending = pending.difference(styles);
            if clear_text_symbols {
                *text_symbols_pending = false;
            }
            if pending.is_empty() {
                *self = if loaded.is_empty() {
                    Self::Idle
                } else {
                    Self::Ready { loaded: *loaded }
                };
            }
        }
    }
}

pub(in super::super) fn step_segoe(state: &mut SegoeState, event: SegoeEvent) -> SegoeEffect {
    match event {
        SegoeEvent::Request { styles, needs_text_symbols, text_symbols_loaded } => {
            if let SegoeState::Pending { text_symbols_pending: true, held_back, .. } = state
                && !text_symbols_loaded
                && needs_text_symbols
            {
                *held_back = true;
                return SegoeEffect::HoldBack;
            }
            let needed = if text_symbols_loaded {
                SegoeStyles::NONE
            } else {
                styles.difference(state.known())
            };
            if !needed.is_empty() {
                let allow_text_symbols =
                    !text_symbols_loaded && !state.text_symbols_pending() && needs_text_symbols;
                return SegoeEffect::Load { styles: needed, allow_text_symbols };
            }
            if let SegoeState::Pending { loaded, held_back, .. } = state
                && (loaded.is_empty() || !styles.difference(*loaded).is_empty())
            {
                *held_back = true;
                return SegoeEffect::HoldBack;
            }
            SegoeEffect::AlreadyLoaded
        }
        SegoeEvent::Enqueue { styles, with_text_symbols } => {
            match state {
                SegoeState::Idle => {
                    *state = SegoeState::Pending {
                        loaded: SegoeStyles::NONE,
                        pending: styles,
                        text_symbols_pending: with_text_symbols,
                        held_back: false,
                    };
                }
                SegoeState::Ready { loaded } => {
                    *state = SegoeState::Pending {
                        loaded: *loaded,
                        pending: styles,
                        text_symbols_pending: with_text_symbols,
                        held_back: false,
                    };
                }
                SegoeState::Pending { pending, text_symbols_pending, .. } => {
                    pending.insert(styles);
                    *text_symbols_pending |= with_text_symbols;
                }
            }
            SegoeEffect::AlreadyLoaded
        }
        SegoeEvent::Complete { styles, checked_text_symbols } => match state {
            SegoeState::Idle => {
                *state = SegoeState::Ready { loaded: styles };
                SegoeEffect::Settled {
                    newly_loaded: !styles.is_empty(),
                    relayout_held_back: false,
                }
            }
            SegoeState::Ready { loaded } => {
                let newly_loaded = !loaded.contains(styles);
                loaded.insert(styles);
                SegoeEffect::Settled { newly_loaded, relayout_held_back: false }
            }
            SegoeState::Pending { loaded, pending, text_symbols_pending, held_back } => {
                let newly_loaded = !loaded.contains(styles);
                loaded.insert(styles);
                *pending = pending.difference(styles);
                if checked_text_symbols {
                    *text_symbols_pending = false;
                }
                if pending.is_empty() {
                    let relayout_held_back = *held_back;
                    *state = SegoeState::Ready { loaded: *loaded };
                    SegoeEffect::Settled { newly_loaded, relayout_held_back }
                } else {
                    SegoeEffect::Settled { newly_loaded, relayout_held_back: false }
                }
            }
        },
    }
}

/// Per-`TextSystem` state tracking Windows direct-path fast-path machines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct WindowsFastPathState {
    pub(in super::super) msyh: MsyhState,
    pub(in super::super) segoe: SegoeState,
    /// Optional synthetic fonts directory override for unit tests off Windows (and isolated tests
    /// on Windows). Production builds never store a path here.
    #[cfg(test)]
    pub(in super::super) test_fonts_dir: Option<PathBuf>,
}

/// O(1) amortized monotonic lookup of per-byte `(weight, italic)` for Windows fast-path face
/// selection, plus layout-wide weight/style unions so already-known layouts skip per-char work.
pub(in super::super) struct SpanStyleLookup<'a> {
    base_weight: f32,
    base_italic: bool,
    spans: &'a [crate::Span],
    has_weight_spans: bool,
    has_italic_spans: bool,
    weights: Option<rune_text_types::span::map::SpanMap<f32>>,
    italics: Option<rune_text_types::span::map::SpanMap<()>>,
    pub(in super::super) all_msyh: MsyhWeights,
    pub(in super::super) all_segoe: SegoeStyles,
}

impl<'a> SpanStyleLookup<'a> {
    pub(in super::super) fn new(style: rune_core::tok::TextStyle, spans: &'a [crate::Span]) -> Self {
        let mut has_weight_spans = false;
        let mut has_italic_spans = false;
        let mut all_msyh = MsyhWeights::for_weight(style.weight);
        let mut all_segoe = SegoeStyles::for_style(style.weight, style.italic);
        for span in spans {
            if let Some(w) = span.weight {
                has_weight_spans = true;
                all_msyh.insert(MsyhWeights::for_weight(w));
                all_segoe.insert(SegoeStyles::for_style(w, style.italic || span.italic));
            }
            if span.italic {
                has_italic_spans = true;
                all_segoe.insert(SegoeStyles::for_style(
                    span.weight.unwrap_or(style.weight),
                    true,
                ));
            }
        }
        if has_weight_spans && has_italic_spans {
            for span in spans {
                if let Some(w) = span.weight {
                    all_segoe.insert(SegoeStyles::for_style(w, true));
                }
            }
        }
        Self {
            base_weight: style.weight,
            base_italic: style.italic,
            spans,
            has_weight_spans,
            has_italic_spans,
            weights: None,
            italics: None,
            all_msyh,
            all_segoe,
        }
    }

    pub(in super::super) fn weight_at(&mut self, idx: usize) -> f32 {
        if !self.has_weight_spans {
            return self.base_weight;
        }
        let map = self.weights.get_or_insert_with(|| {
            rune_text_types::span::map::SpanMap::new(
                self.spans
                    .iter()
                    .filter_map(|s| s.weight.map(|w| (s.start as usize..s.end as usize, w))),
            )
        });
        map.get(idx).unwrap_or(self.base_weight)
    }

    pub(in super::super) fn style_at(&mut self, idx: usize) -> (f32, bool) {
        let weight = self.weight_at(idx);
        let italic = if self.base_italic || !self.has_italic_spans {
            self.base_italic
        } else {
            let map = self.italics.get_or_insert_with(|| {
                rune_text_types::span::map::SpanMap::new(
                    self.spans
                        .iter()
                        .filter(|s| s.italic)
                        .map(|s| (s.start as usize..s.end as usize, ())),
                )
            });
            map.get(idx).is_some()
        };
        (weight, italic)
    }
}
