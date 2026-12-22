//! Immutable static [`A11yMore`] templates and thread-local shared [`A11yMoreBox`] handles for
//! the 29 single-scalar accessibility states (7 boolean flags, 2 `sorted` directions, 5
//! `HasPopup`, 2 `Orientation`, 3 `AutoComplete`, 6 `Current`, and 4 boolean `A11yProxy` flags).
//!
//! Every field of [`A11yMore`] is `Send + Sync` and constructible without heap allocation, so the
//! 29 templates live in one immutable `static` array (`0 B` heap). Each thread lazily caches one
//! `Rc`-backed [`A11yMoreBox`] per touched preset behind a `OnceCell` array, so subsequent callers
//! clone the shared handle instead of allocating a boxed [`A11yMore`].

use std::cell::OnceCell;

use super::payload::A11yPayload;
use super::{
    A11yMore, A11yMoreBox, A11yMoreFlags, A11yProxy, AutoComplete, Current, HasPopup, Orientation,
};
use crate::a11y::A11yTextActions;

/// All-`Copy` override bag so `const fn build` constructs [`A11yMore`] directly without a
/// partially-moved `A11yMore` temporary in `const` evaluation.
#[derive(Clone, Copy)]
struct Spec {
    flags: u8,
    sorted: Option<bool>,
    has_popup: Option<HasPopup>,
    orientation: Option<Orientation>,
    auto_complete: Option<AutoComplete>,
    current: Option<Current>,
    clip: bool,
    omit_bounds: bool,
    focused: bool,
    modal: bool,
}

impl Spec {
    const EMPTY: Self = Self {
        flags: 0,
        sorted: None,
        has_popup: None,
        orientation: None,
        auto_complete: None,
        current: None,
        clip: false,
        omit_bounds: false,
        focused: false,
        modal: false,
    };
}

const fn build(s: Spec) -> A11yMore {
    A11yMore {
        description: None,
        role_description: None,
        value: None,
        range: None,
        set: None,
        shortcut: None,
        active: None,
        flags: A11yMoreFlags(s.flags),
        sorted: s.sorted,
        href: None,
        labelled_by: None,
        described_by: None,
        row_count: None,
        column_count: None,
        row_index: None,
        column_index: None,
        row_span: None,
        column_span: None,
        has_popup: s.has_popup,
        orientation: s.orientation,
        auto_complete: s.auto_complete,
        current: s.current,
        controls: None,
        owns: None,
        list_start: None,
        test_id: None,
        proxy: A11yProxy {
            clip: s.clip,
            scroll_y: None,
            selected: None,
            actions: None,
            text_actions: A11yTextActions::EMPTY,
            omit_bounds: s.omit_bounds,
            focused: s.focused,
            modal: s.modal,
        },
        settle_announce: None,
    }
}

macro_rules! define_presets {
    ($( $Variant:ident => $field:ident : $val:expr ),+ $(,)?) => {
        /// Identifier for one of the 29 immutable single-scalar [`A11yMore`] presets.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub(super) enum PresetId {
            $( $Variant, )+
        }

        impl PresetId {
            pub(super) const COUNT: usize = [$( Self::$Variant ),+].len();
        }

        static PRESETS: [A11yMore; PresetId::COUNT] = [
            $( build(Spec { $field: $val, ..Spec::EMPTY }), )+
        ];
    };
}

define_presets! {
    Busy => flags: A11yMoreFlags::BUSY,
    Invalid => flags: A11yMoreFlags::INVALID,
    Multiselectable => flags: A11yMoreFlags::MULTISELECTABLE,
    Required => flags: A11yMoreFlags::REQUIRED,
    DisabledPressable => flags: A11yMoreFlags::DISABLED_PRESSABLE,
    ReadOnly => flags: A11yMoreFlags::READ_ONLY,
    HitBox => flags: A11yMoreFlags::HIT_BOX,
    SortedAsc => sorted: Some(true),
    SortedDesc => sorted: Some(false),
    HasPopupMenu => has_popup: Some(HasPopup::Menu),
    HasPopupListbox => has_popup: Some(HasPopup::Listbox),
    HasPopupTree => has_popup: Some(HasPopup::Tree),
    HasPopupGrid => has_popup: Some(HasPopup::Grid),
    HasPopupDialog => has_popup: Some(HasPopup::Dialog),
    OrientationHorizontal => orientation: Some(Orientation::Horizontal),
    OrientationVertical => orientation: Some(Orientation::Vertical),
    AutoCompleteInline => auto_complete: Some(AutoComplete::Inline),
    AutoCompleteList => auto_complete: Some(AutoComplete::List),
    AutoCompleteBoth => auto_complete: Some(AutoComplete::Both),
    CurrentPage => current: Some(Current::Page),
    CurrentStep => current: Some(Current::Step),
    CurrentLocation => current: Some(Current::Location),
    CurrentDate => current: Some(Current::Date),
    CurrentTime => current: Some(Current::Time),
    CurrentTrue => current: Some(Current::True),
    ProxyClip => clip: true,
    ProxyOmitBounds => omit_bounds: true,
    ProxyFocused => focused: true,
    ProxyModal => modal: true,
}

impl PresetId {
    #[inline]
    pub(super) const fn sorted(ascending: bool) -> Self {
        if ascending { Self::SortedAsc } else { Self::SortedDesc }
    }

    #[inline]
    pub(super) const fn has_popup(kind: HasPopup) -> Self {
        match kind {
            HasPopup::Menu => Self::HasPopupMenu,
            HasPopup::Listbox => Self::HasPopupListbox,
            HasPopup::Tree => Self::HasPopupTree,
            HasPopup::Grid => Self::HasPopupGrid,
            HasPopup::Dialog => Self::HasPopupDialog,
        }
    }

    #[inline]
    pub(super) const fn orientation(orientation: Orientation) -> Self {
        match orientation {
            Orientation::Horizontal => Self::OrientationHorizontal,
            Orientation::Vertical => Self::OrientationVertical,
        }
    }

    #[inline]
    pub(super) const fn auto_complete(mode: AutoComplete) -> Self {
        match mode {
            AutoComplete::Inline => Self::AutoCompleteInline,
            AutoComplete::List => Self::AutoCompleteList,
            AutoComplete::Both => Self::AutoCompleteBoth,
        }
    }

    #[inline]
    pub(super) const fn current(current: Current) -> Self {
        match current {
            Current::Page => Self::CurrentPage,
            Current::Step => Self::CurrentStep,
            Current::Location => Self::CurrentLocation,
            Current::Date => Self::CurrentDate,
            Current::Time => Self::CurrentTime,
            Current::True => Self::CurrentTrue,
        }
    }
}

rune_core::tls::thread_local! {
    static BOXES: [OnceCell<A11yMoreBox>; PresetId::COUNT] =
        const { [const { OnceCell::new() }; PresetId::COUNT] };
}

/// Returns the static immutable [`A11yMore`] corresponding to `id`.
#[inline(always)]
pub(super) fn get(id: PresetId) -> &'static A11yMore {
    &PRESETS[id as usize]
}

/// Returns a cloned handle to this thread's cached [`A11yMoreBox`] for `id`, falling back to a
/// standalone handle if TLS is unavailable during thread teardown.
#[inline]
pub(super) fn shared(id: PresetId) -> A11yMoreBox {
    BOXES
        .try_with(|slots| {
            slots[id as usize]
                .get_or_init(|| A11yMoreBox::new(A11yPayload::Preset(id)))
                .clone()
        })
        .unwrap_or_else(|_| A11yMoreBox::new(A11yPayload::Preset(id)))
}

const _: () = assert!(PresetId::COUNT == 29);
