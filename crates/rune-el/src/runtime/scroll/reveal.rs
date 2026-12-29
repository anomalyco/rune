/// One `Tx::scroll_into_view`, `Tx::scroll_center` or `Tx::scroll_center_highlight_*` request.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct ScrollReveal {
    pub scope: Option<String>,
    pub key: String,
    /// Optional `TextHighlight` key resolved anywhere inside `key`'s subtree.
    pub highlight: Option<String>,
    /// Centre the target vertically rather than scroll it just into view.
    pub center: bool,
    /// Explicit alignment from `Tx::scroll_key_glide`, overriding `center` when set.
    pub align: Option<crate::ScrollAlign>,
    /// Explicit glide options from `Tx::scroll_key_glide`.
    pub glide: Option<crate::ScrollGlide>,
    /// Skip vertical scrolling when the target is already fully visible inside the viewport.
    pub unless_visible: bool,
    /// Glide there on the scroll spring rather than jump.
    pub animated: bool,
    /// Also scroll every enclosing ancestor scroll viewport beyond the nearest one.
    pub all_ancestors: bool,
    /// Expand each viewport's reveal margin to clear any active explicit focus ring.
    pub focus_ring: bool,
    /// Which scroll axes this reveal may move.
    pub axes: crate::el::ScrollAxes,
    /// Per-viewport axes already scrolled or halted by a handler that this reveal must skip.
    pub skip_viewports: Vec<(crate::NodeId, crate::el::ScrollAxes)>,
}

impl ScrollReveal {
    pub fn into_view(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, align: None, glide: None, unless_visible: false, animated: false, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn into_view_all(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, align: None, glide: None, unless_visible: false, animated: false, all_ancestors: true, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn for_focus(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, align: None, glide: None, unless_visible: false, animated: false, all_ancestors: true, focus_ring: true, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn center(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, align: None, glide: None, unless_visible: false, animated, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn center_unless_visible(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, align: None, glide: None, unless_visible: true, animated, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn center_highlight(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, align: None, glide: None, unless_visible: false, animated, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn center_highlight_unless_visible(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, align: None, glide: None, unless_visible: true, animated, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    pub fn aligned(scope: Option<String>, key: String, align: crate::ScrollAlign, glide: crate::ScrollGlide) -> Self {
        let center = matches!(align, crate::ScrollAlign::Center);
        let animated = !glide.motion_curve().is_instant();
        ScrollReveal { scope, key, highlight: None, center, align: Some(align), glide: Some(glide), unless_visible: false, animated, all_ancestors: false, focus_ring: false, axes: crate::el::ScrollAxes::Both, skip_viewports: Vec::new() }
    }

    /// Drops the requested axes, returning `None` when neither axis remains.
    pub fn without_axes(mut self, skip_x: bool, skip_y: bool) -> Option<Self> {
        self.axes = match (self.axes.x() && !skip_x, self.axes.y() && !skip_y) {
            (true, true) => crate::el::ScrollAxes::Both,
            (true, false) => crate::el::ScrollAxes::X,
            (false, true) => crate::el::ScrollAxes::Y,
            (false, false) => return None,
        };
        Some(self)
    }

    /// Marks `viewport` so this reveal leaves the requested axes untouched.
    pub fn skip_viewport(&mut self, viewport: crate::NodeId, skip_x: bool, skip_y: bool) {
        let added = match (skip_x, skip_y) {
            (true, true) => crate::el::ScrollAxes::Both,
            (true, false) => crate::el::ScrollAxes::X,
            (false, true) => crate::el::ScrollAxes::Y,
            (false, false) => return,
        };
        if let Some((_, axes)) = self.skip_viewports.iter_mut().find(|(id, _)| *id == viewport) {
            if *axes != added {
                *axes = crate::el::ScrollAxes::Both;
            }
        } else {
            self.skip_viewports.push((viewport, added));
        }
    }

    /// Whether this reveal may scroll `viewport` horizontally.
    #[inline]
    pub fn allows_x(&self, viewport: crate::NodeId) -> bool {
        self.axes.x() && !self.skip_viewports.iter().any(|&(id, a)| id == viewport && a.x())
    }

    /// Whether this reveal may scroll `viewport` vertically.
    #[inline]
    pub fn allows_y(&self, viewport: crate::NodeId) -> bool {
        self.axes.y() && !self.skip_viewports.iter().any(|&(id, a)| id == viewport && a.y())
    }
}
