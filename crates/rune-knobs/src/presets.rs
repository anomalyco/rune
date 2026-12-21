//! Presets: where a preset's values come from, and applying, saving, deleting and copying them.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::{DEFAULT, Group, Knob, Knobs};

/// Where a preset's values come from, borrowed, so [`Knobs::drifted`] (run for every preset row
/// and Reset button drawn) and [`Knobs::apply`] read values without building [`Knobs::preset`]'s
/// map of owned `String` keys.
#[derive(Clone, Copy)]
enum PresetSrc<'a> {
    Declared(&'static [(&'static str, f32)]),
    Saved(&'a BTreeMap<String, f32>),
    Default,
}

impl PresetSrc<'_> {
    /// `k`'s value in the preset: the last pair naming it (as `extend` leaves the map), or its
    /// default where the preset leaves it out.
    fn value(self, k: &Knob) -> f32 {
        match self {
            Self::Declared(vals) => vals
                .iter()
                .rev()
                .find(|(n, _)| *n == k.name)
                .map_or(k.default, |&(_, v)| v),
            Self::Saved(vals) => vals.get(k.name).copied().unwrap_or(k.default),
            Self::Default => k.default,
        }
    }
}

impl Knobs {
    /// Back to the active preset, or, already there, to the defaults.
    pub fn reset(&mut self, g: &Group) {
        #[cfg(feature = "panel")]
        {
            if let Some(name) = self.active.get(g.name).cloned() {
                if self.drifted(g, &name) {
                    self.apply(g, &name);
                    return;
                }
            }
        }
        self.checkpoint();
        for k in g.knobs {
            self.values.remove(k.name);
        }
        #[cfg(feature = "panel")]
        self.active.remove(g.name);
    }

    /// A preset's values for every knob in `g`, defaults filled in; "Default" is the defaults.
    pub fn preset(&self, g: &Group, name: &str) -> Option<BTreeMap<String, f32>> {
        let mut out: BTreeMap<String, f32> = g.knobs.iter().map(|k| (k.name.to_owned(), k.default)).collect();
        if let Some(p) = g.presets.iter().find(|p| p.name == name) {
            out.extend(p.values.iter().map(|(n, v)| ((*n).to_owned(), *v)));
        } else if let Some((_, v)) = self.saved.get(g.name).and_then(|s| s.iter().find(|(n, _)| n == name)) {
            out.extend(v.iter().filter(|(n, _)| g.knobs.iter().any(|k| k.name == *n)).map(|(n, v)| (n.clone(), *v)));
        } else if name != DEFAULT {
            return None;
        }
        Some(out)
    }
    /// Where preset `name` takes its values from, in [`Knobs::preset`]'s order; `None` for none.
    fn preset_src(&self, g: &Group, name: &str) -> Option<PresetSrc<'_>> {
        if let Some(p) = g.presets.iter().find(|p| p.name == name) {
            Some(PresetSrc::Declared(p.values))
        } else if let Some((_, v)) = self
            .saved
            .get(g.name)
            .and_then(|s| s.iter().find(|(n, _)| n == name))
        {
            Some(PresetSrc::Saved(v))
        } else {
            (name == DEFAULT).then_some(PresetSrc::Default)
        }
    }
    pub fn apply(&mut self, g: &Group, name: &str) {
        let Some(src) = self.preset_src(g, name) else {
            return;
        };
        // `checkpoint` and `set` need `self` mutably, so read the values out first.
        let vals: Vec<f32> = g.knobs.iter().map(|k| src.value(k)).collect();
        self.checkpoint();
        for (k, v) in g.knobs.iter().zip(vals) {
            if v == k.default {
                self.values.remove(k.name);
            } else {
                self.set(k, v);
            }
        }
        #[cfg(feature = "panel")]
        if name == DEFAULT {
            self.active.remove(g.name);
        } else {
            self.active.insert(g.name.to_owned(), name.to_owned());
        }
    }
    /// The preset `g` last applied ("Default" if none).
    #[cfg(feature = "panel")]
    pub fn active(&self, g: &Group) -> &str {
        self.active.get(g.name).map_or(DEFAULT, |s| s.as_str())
    }
    /// The preset `g` last applied ("Default" without the `panel` feature).
    #[cfg(not(feature = "panel"))]
    pub fn active(&self, _g: &Group) -> &str {
        DEFAULT
    }
    /// The values have moved off preset `name`.
    pub fn drifted(&self, g: &Group, name: &str) -> bool {
        let Some(src) = self.preset_src(g, name) else {
            return false;
        };
        g.knobs
            .iter()
            .any(|k| (self.get(k) - k.clamp(src.value(k))).abs() > 1e-4)
    }
    /// Saves `g`'s values as a new preset and makes it active.
    pub fn save(&mut self, g: &Group) -> String {
        let vals = g.knobs.iter().map(|k| (k.name.to_owned(), self.get(k))).collect();
        let list = self.saved.entry(g.name.to_owned()).or_default();
        let mut name = String::with_capacity(12);
        for n in 1u64.. {
            name.clear();
            write!(name, "Saved {n}").ok();
            if !list.iter().any(|(s, _)| *s == name) {
                break;
            }
        }
        list.push((name.clone(), vals));
        #[cfg(feature = "panel")]
        self.active.insert(g.name.to_owned(), name.clone());
        name
    }
    pub fn delete(&mut self, g: &Group, name: &str) {
        if let Some(list) = self.saved.get_mut(g.name) {
            list.retain(|(n, _)| n != name);
        }
        #[cfg(feature = "panel")]
        if self.active.get(g.name).is_some_and(|a| a == name) {
            self.active.remove(g.name);
        }
    }

    /// `name = value` lines for `g`'s knobs; a choice adds its label.
    pub fn code(&self, g: &Group) -> String {
        let mut out = String::with_capacity(g.knobs.len().saturating_mul(24));
        let mut num = String::with_capacity(16);
        for (i, k) in g.knobs.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let v = self.get(k);
            num.clear();
            write!(num, "{v:.3}").ok();
            let trimmed = num.trim_end_matches('0').trim_end_matches('.');
            let trimmed = if trimmed == "-0" { "0" } else { trimmed };
            match k.labels.get(k.choice_index(v)) {
                Some(label) => {
                    write!(out, "{} = {trimmed} ({label})", k.name).ok();
                }
                None => {
                    write!(out, "{} = {trimmed}", k.name).ok();
                }
            }
        }
        out
    }
}
