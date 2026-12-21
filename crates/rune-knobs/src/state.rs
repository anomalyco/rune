//! Panel interaction and undoable knob values.

use crate::{FOLD_TIME, Group, Knob, Knobs, SIDE_MAX, SIDE_MIN, SIDE_W, SLIDE_BOUNCE, SLIDE_TIME};

impl Knobs {
    /// The side panel's spring, from [`SLIDE_TIME`] and [`SLIDE_BOUNCE`].
    pub fn slide(&self) -> rune::Spring {
        rune::Spring::new(self.get(&SLIDE_TIME), self.get(&SLIDE_BOUNCE))
    }

    pub fn get(&self, k: &Knob) -> f32 {
        if !cfg!(feature = "panel") {
            return k.default;
        }
        k.clamp(self.values.get(k.name).copied().unwrap_or(k.default))
    }
    pub fn set(&mut self, k: &Knob, v: f32) {
        let v = k.clamp(v);
        // A drag sets the same knob every frame: overwrite by borrowed key, allocating only once.
        if let Some(slot) = self.values.get_mut(k.name) {
            *slot = v;
        } else {
            self.values.insert(k.name.to_owned(), v);
        }
    }

    /// The floating panel's offset `[dx, dy]` in window points from its default top-right dock.
    #[cfg(feature = "panel")]
    pub fn panel_offset(&self) -> [f32; 2] {
        self.current_panel_offset()
    }
    /// The floating panel's offset `[dx, dy]` in window points (`[0.0, 0.0]` without `panel`).
    #[cfg(not(feature = "panel"))]
    pub fn panel_offset(&self) -> [f32; 2] {
        [0.0, 0.0]
    }
    /// Resets the floating panel back to its default top-right dock position `[0.0, 0.0]`.
    pub fn reset_panel_offset(&mut self) {
        #[cfg(feature = "panel")]
        {
            self.panel_offset = [0.0, 0.0];
            self.reset_panel_drag();
        }
    }

    /// The side panel's width, open or not.
    pub fn side_w(&self) -> f32 {
        if self.width > 0.0 { self.width.clamp(SIDE_MIN, SIDE_MAX) } else { SIDE_W }
    }
    /// How much room the side panel takes from the page: its width while open, else 0.
    pub fn side_room(&self) -> f32 {
        if cfg!(feature = "panel") && self.open { self.side_w() } else { 0.0 }
    }
    /// The side panel's fold spring, from [`FOLD_TIME`].
    pub fn fold_spring(&self) -> rune::Spring {
        rune::Spring::new(self.get(&FOLD_TIME), 0.0)
    }
    /// Whether side panel section `name` is folded, given whether it would be by default.
    pub fn is_folded(&self, name: &str, by_default: bool) -> bool {
        if self.folded.contains(name) {
            true
        } else if self.unfolded.contains(name) {
            false
        } else {
            by_default
        }
    }
    /// Folds or opens a side panel section, and remembers it.
    pub fn set_folded(&mut self, name: &str, fold: bool) {
        let (on, off) = if fold {
            (&mut self.folded, &mut self.unfolded)
        } else {
            (&mut self.unfolded, &mut self.folded)
        };
        off.remove(name);
        if !on.contains(name) {
            on.insert(name.to_owned());
        }
    }

    /// Opens the panel. Coming from shut, every section starts folded, a list of all the parts,
    /// except the group last used if it was left open (and so its page).
    pub fn show(&mut self) {
        if !self.open {
            let keep = self.group.as_ref().filter(|g| self.unfolded.contains(g.as_str())).cloned();
            self.folded.clear();
            self.unfolded.clear();
            self.unfolded.extend(keep);
        }
        self.open = true;
        self.picking = false;
        #[cfg(feature = "panel")]
        {
            self.kbd = false;
            self.reset_panel_drag();
            self.close_menu();
        }
    }
    /// Starts picking a region of the window with the pointer.
    pub fn pick_region(&mut self) {
        #[cfg(feature = "panel")]
        self.close_menu();
        self.picking = true;
        #[cfg(feature = "panel")]
        {
            self.hover = None;
        }
    }
    /// The group the panel shows, if not picking.
    pub fn current(&self, groups: &[Group]) -> Option<Group> {
        if self.picking {
            return None;
        }
        self.group.as_deref().and_then(|n| groups.iter().find(|g| g.name == n)).or(groups.first()).copied()
    }
    /// Puts the pointer over knob `name` (and option `option` of a choice), for a still or a test.
    #[cfg(feature = "panel")]
    pub fn hover(&mut self, name: &str, option: Option<usize>) {
        name.clone_into(self.hot.get_or_insert_with(String::new));
        self.hot_opt = option.map(|j| (name.to_owned(), j));
    }
    /// Puts the pointer over knob `name` (no-op without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn hover(&mut self, _name: &str, _option: Option<usize>) {}
    /// Sets the filter's text, in the field and in `query`.
    pub fn set_query(&mut self, q: &str) {
        #[cfg(feature = "panel")]
        self.close_menu();
        q.clone_into(&mut self.query);
        #[cfg(feature = "panel")]
        self.sync_edit();
    }
    /// Brings the field's text to `query`, if the app changed `query` itself.
    #[cfg(feature = "panel")]
    pub(crate) fn sync_edit(&mut self) {
        if self.edit.text != self.query {
            self.edit.replace_text(self.query.clone());
        }
    }
    /// Starts filtering, as `/` does: the field takes focus with its text selected, so typing
    /// replaces it.
    pub fn filter(&mut self, query: &str) {
        self.set_query(query);
        self.start_filter();
    }
    pub(crate) fn start_filter(&mut self) {
        #[cfg(feature = "panel")]
        {
            self.close_menu();
            self.sync_edit();
        }
        self.filtering = true;
        #[cfg(feature = "panel")]
        {
            self.edit.focused = true;
            self.edit.set_selection(0, self.edit.text.len());
        }
    }
    /// Stops filtering; focus goes back to the panel.
    pub(crate) fn stop_filter(&mut self) {
        self.filtering = false;
        #[cfg(feature = "panel")]
        {
            self.edit.focused = false;
        }
    }
    /// The field's model, for [`rune::El::on_edit`].
    #[cfg(feature = "panel")]
    pub(crate) fn edit_mut(&mut self) -> &mut rune::TextEdit {
        &mut self.edit
    }
    /// The field's model as the view draws it.
    #[cfg(feature = "panel")]
    pub(crate) fn edit(&self) -> &rune::TextEdit {
        &self.edit
    }
    /// The field changed: `query` follows.
    #[cfg(feature = "panel")]
    pub(crate) fn edited(&mut self) {
        self.query.clone_from(&self.edit.text);
    }
    pub fn close(&mut self) {
        self.open = false;
        self.picking = false;
        self.stop_filter();
        #[cfg(feature = "panel")]
        {
            self.kbd = false;
            self.close_menu();
            self.hot = None;
            self.hot_opt = None;
            self.drag = None;
            self.reset_panel_drag();
        }
    }
    pub fn toggle(&mut self) {
        if self.open { self.close() } else { self.show() }
    }
    /// Shows `group`'s knobs.
    pub fn pick(&mut self, group: &str) {
        #[cfg(feature = "panel")]
        if self.group.as_deref() != Some(group) {
            self.cursor = 0;
        }
        group.clone_into(self.group.get_or_insert_with(String::new));
        self.set_folded(group, false);
        self.picking = false;
        #[cfg(feature = "panel")]
        self.close_menu();
    }

    /// One step of `d` up or down (⇧ for 10×; a choice moves one option), undoable.
    #[cfg(feature = "panel")]
    pub(crate) fn step(&mut self, d: &Knob, up: bool, big: bool) {
        let unit = if !d.labels.is_empty() { 1.0 } else if d.step > 0.0 { d.step } else { (d.max - d.min) / 100.0 };
        let unit = if big && d.labels.is_empty() { unit * 10.0 } else { unit };
        let before = self.get(d);
        self.checkpoint();
        self.set(d, before + if up { unit } else { -unit });
        if self.get(d) == before && self.undo.back() == Some(&self.values) {
            self.undo.pop_back();
        }
    }

    /// Anything Reset would change in `g`.
    #[cfg(feature = "panel")]
    pub fn can_reset(&self, g: &Group) -> bool {
        g.knobs.iter().any(|k| (self.get(k) - k.default).abs() > 1e-4) || self.active.get(g.name).is_some_and(|a| self.drifted(g, a))
    }
    /// Anything Reset would change in `g` (`false` without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn can_reset(&self, _g: &Group) -> bool {
        false
    }

    /// Remembers the values for Undo, once per change: call it before a change the panel makes
    /// itself (a drag calls it once, as it starts). A new change drops what Redo had.
    pub fn checkpoint(&mut self) {
        #[cfg(feature = "panel")]
        {
            if self.undo.back() != Some(&self.values) {
                self.undo.push_back(self.values.clone());
                if self.undo.len() > 100 {
                    self.undo.pop_front();
                }
            }
            self.redo.clear();
        }
    }
    /// Sets `k` to `v` so Undo can take it back.
    pub fn change(&mut self, k: &Knob, v: f32) {
        if (self.get(k) - k.clamp(v)).abs() > 1e-6 {
            self.checkpoint();
            self.set(k, v);
        }
    }
    /// Takes back the last change. True if there was one.
    #[cfg(feature = "panel")]
    pub fn undo(&mut self) -> bool {
        let Some(v) = self.undo.pop_back() else { return false };
        self.redo.push(std::mem::replace(&mut self.values, v));
        true
    }
    /// Takes back the last change (`false` without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn undo(&mut self) -> bool {
        false
    }
    /// Puts back the change Undo took. True if there was one.
    #[cfg(feature = "panel")]
    pub fn redo(&mut self) -> bool {
        let Some(v) = self.redo.pop() else { return false };
        self.undo.push_back(std::mem::replace(&mut self.values, v));
        true
    }
    /// Puts back the change Undo took (`false` without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn redo(&mut self) -> bool {
        false
    }
    #[cfg(feature = "panel")]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    #[cfg(not(feature = "panel"))]
    pub fn can_undo(&self) -> bool {
        false
    }
    #[cfg(feature = "panel")]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    #[cfg(not(feature = "panel"))]
    pub fn can_redo(&self) -> bool {
        false
    }

    /// What `k` was when the values were last kept.
    pub fn kept_value(&self, k: &Knob) -> f32 {
        k.clamp(self.kept.get(k.name).copied().unwrap_or(k.default))
    }
    /// `k` has moved off its kept value.
    pub fn differs(&self, k: &Knob) -> bool {
        (self.get(k) - self.kept_value(k)).abs() > 1e-4
    }
    /// Keeps every value as it is now, as what Revert goes back to.
    pub fn keep(&mut self) {
        self.kept.clone_from(&self.values);
    }
    /// Keeps `knobs` as they are now, the rest as they were kept.
    pub fn keep_some(&mut self, knobs: &[Knob]) {
        for k in knobs {
            match self.values.get(k.name) {
                Some(v) => self.kept.insert(k.name.to_owned(), *v),
                None => self.kept.remove(k.name),
            };
        }
    }
    /// Puts `knobs` back to their kept values, undoably.
    pub fn revert(&mut self, knobs: &[Knob]) {
        if !knobs.iter().any(|k| self.differs(k)) {
            return;
        }
        self.checkpoint();
        for k in knobs {
            match self.kept.get(k.name) {
                Some(v) => self.values.insert(k.name.to_owned(), *v),
                None => self.values.remove(k.name),
            };
        }
    }

    /// Each of `g`'s knobs to a random value in its range.
    #[cfg(feature = "panel")]
    pub fn random(&mut self, g: &Group) {
        self.checkpoint();
        if self.seed == 0 {
            self.seed = rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64) | 1;
        }
        for k in g.knobs {
            // xorshift64
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            let (lo, hi) = k.bounds();
            let (lo, hi) = (lo as f64, hi as f64);
            let f = (self.seed >> 40) as f64 / (1u64 << 24) as f64;
            self.set(k, (lo + f * (hi - lo)).clamp(lo, hi) as f32);
        }
    }
    /// Each of `g`'s knobs to a random value in its range (no-op without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn random(&mut self, _g: &Group) {}

    /// Puts one knob back to its default, undoably.
    pub fn reset_knob(&mut self, d: &Knob) {
        if self.values.contains_key(d.name) {
            self.checkpoint();
            self.values.remove(d.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Group, Knob, Knobs, Preset};

    const A: Knob = Knob::new("A", 0.0, 10.0, 5.0);
    const B: Knob = Knob::new("B", 0.0, 4.0, 1.0);
    const G: Group = Group::new("G", "g", &[A, B]).presets(&[Preset {
        name: "Wide",
        values: &[("A", 9.0), ("B", 1.0)],
    }]);

    #[test]
    fn values_and_saved_maps_work_without_panel_state() {
        let mut k = Knobs::default();
        assert!(k.values.is_empty());
        assert!(k.saved.is_empty());
        assert_eq!(k.panel_offset(), [0.0, 0.0]);
        assert!(!k.can_undo());
        assert!(!k.can_redo());
        assert!(!k.undo());
        assert!(!k.redo());
        let copy = k.clone();
        assert_eq!(copy, k);
        assert!(!format!("{k:?}").is_empty());

        k.set(&A, 8.0);
        assert_eq!(k.values.get(A.name), Some(&8.0));
        k.set(&A, 99.0);
        assert_eq!(k.values.get(A.name), Some(&10.0));

        let wide = k.preset(&G, "Wide").expect("declared preset");
        assert_eq!(wide.get(A.name), Some(&9.0));
        assert_eq!(wide.get(B.name), Some(&1.0));
        assert!(k.preset(&G, "Missing").is_none());

        k.apply(&G, "Wide");
        assert_eq!(k.values.get(A.name), Some(&9.0));
        assert!(!k.values.contains_key(B.name));

        let saved_name = k.save(&G);
        assert_eq!(saved_name, "Saved 1");
        assert_eq!(k.saved.get(G.name).map(Vec::len), Some(1));
        assert!(k.preset(&G, &saved_name).is_some());

        #[cfg(feature = "panel")]
        assert_eq!(k.code(&G), "A = 9\nB = 1");
        #[cfg(not(feature = "panel"))]
        assert_eq!(k.code(&G), "A = 5\nB = 1");

        k.delete(&G, &saved_name);
        assert_eq!(k.saved.get(G.name).map(Vec::len), Some(0));
        assert!(k.preset(&G, &saved_name).is_none());

        k.apply(&G, "Default");
        assert!(k.values.is_empty());

        k.hover("A", None);
        k.reset_panel_offset();
        k.open_groups(&[G]);
        k.filter_groups(&[G], "a");
        assert!(!k.open_choice(&[G], "A"));

        #[cfg(not(feature = "panel"))]
        {
            k.set(&A, 7.0);
            assert_eq!(k.get(&A), A.default);
            assert_eq!(k.active(&G), "Default");
            assert!(!k.can_reset(&G));
            k.reset(&G);
            assert!(k.values.is_empty());
            assert!(!k.can_undo());
            assert!(!k.can_redo());
            k.random(&G);
            assert!(k.values.is_empty());
        }
    }
}
