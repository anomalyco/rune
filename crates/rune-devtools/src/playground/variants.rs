//! Variants: a story's state made with one of its named tweaks, picked by 1 to 9.

use super::*;

/// Formats a rejected variant out of line: only a bad `--variant` pays for it.
#[cold]
#[inline(never)]
fn variant_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

impl LiveCore {
    /// The open story's variants' names, in key order.
    #[doc(hidden)] pub fn variants(&self) -> &[&'static str] {
        self.variants_of(self.selected)
    }

    fn variants_of(&self, i: usize) -> &[&'static str] {
        self.stories.get(i).map_or(&[], |s| &s.variants)
    }

    /// Resolves `variant` (1-based index or name, exact then ASCII case-insensitive) for story
    /// `i` without mutating selection state.
    #[doc(hidden)] pub fn resolve_variant(&self, i: usize, variant: &str) -> Result<usize, String> {
        let names = self.variants_of(i);
        let by_number = variant.parse::<usize>().ok().filter(|n| (1..=names.len()).contains(n)).map(|n| n - 1);
        let by_name = || names.iter().position(|n| *n == variant).or_else(|| names.iter().position(|n| n.eq_ignore_ascii_case(variant)));
        match by_number.or_else(by_name) {
            Some(n) => Ok(n),
            None if names.is_empty() => Err(variant_err(format_args!("{:?} has no variants", self.path(i)))),
            None => Err(variant_err(format_args!("no variant {variant:?} of {:?}; it has: {}", self.path(i), names.join(", ")))),
        }
    }

    /// `--variant`: story `name` (else the first) opens on the variant `variant` names, by
    /// number from 1 or by name.
    #[doc(hidden)] pub fn pick(&mut self, name: Option<&str>, variant: &str) -> Result<(), String> {
        let i = name.and_then(|n| self.find(n)).unwrap_or(self.selected);
        self.variant[i] = self.resolve_variant(i, variant)?;
        // A story's stage outlives a switch away; made again, it takes the variant.
        if let Some(own) = self.own_slot_mut(i) { own.stage = None; }
        Ok(())
    }

    /// The open story's variant, by index, of those it has.
    #[doc(hidden)] pub fn variant_at(&self) -> usize {
        self.variant.get(self.selected).copied().unwrap_or(0)
    }

    /// What a digit key does: the open story's variant it names, if it has that many.
    #[doc(hidden)] pub fn variant_key(&self, c: char) -> Option<Request> {
        let n = c.to_digit(10).filter(|d| (1..=9).contains(d))? as usize;
        (n <= self.variants().len()).then_some(Request::Variant(n - 1))
    }
}

impl<S: 'static> TypedStage<S> {
    /// Scene `selected`'s variant fn at `at`, if it has variants.
    #[doc(hidden)] pub fn scene_variant(&self, selected: usize, at: usize) -> Option<&dyn Fn(&mut S)> {
        self.variants.iter().filter(|(s, _)| *s == selected).nth(at).map(|(_, apply)| apply.as_ref())
    }
}
