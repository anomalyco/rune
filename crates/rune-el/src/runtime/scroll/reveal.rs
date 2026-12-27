/// One `Tx::scroll_into_view`, `Tx::scroll_center` or `Tx::scroll_center_highlight_*` request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollReveal {
    pub scope: Option<String>,
    pub key: String,
    /// Optional `TextHighlight` key resolved anywhere inside `key`'s subtree.
    pub highlight: Option<String>,
    /// Centre the target vertically rather than scroll it just into view.
    pub center: bool,
    /// Skip vertical scrolling when the target is already fully visible inside the viewport.
    pub unless_visible: bool,
    /// Glide there on the scroll spring rather than jump.
    pub animated: bool,
    /// Also scroll every enclosing ancestor scroll viewport beyond the nearest one.
    pub all_ancestors: bool,
    /// Expand each viewport's reveal margin to clear any active explicit focus ring.
    pub focus_ring: bool,
}

impl ScrollReveal {
    pub fn into_view(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, unless_visible: false, animated: false, all_ancestors: false, focus_ring: false }
    }

    pub fn into_view_all(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, unless_visible: false, animated: false, all_ancestors: true, focus_ring: false }
    }

    pub fn for_focus(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, unless_visible: false, animated: false, all_ancestors: true, focus_ring: true }
    }

    pub fn center(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: false, animated, all_ancestors: false, focus_ring: false }
    }

    pub fn center_unless_visible(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: true, animated, all_ancestors: false, focus_ring: false }
    }

    pub fn center_highlight(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: false, animated, all_ancestors: false, focus_ring: false }
    }

    pub fn center_highlight_unless_visible(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: true, animated, all_ancestors: false, focus_ring: false }
    }
}
