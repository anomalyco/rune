//! Finding a story by its path, name or slug, and opening the playground on it: one lookup for
//! `--playground NAME --variant V`, [`Tx::open_playground_at`] and `Runtime::open_playground`.

use std::fmt;

use super::*;

#[doc(hidden)] pub struct StoryPaths<'a>(&'a LiveCore);

impl fmt::Display for StoryPaths<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (idx, &i) in self.0.order.iter().enumerate() {
            if idx > 0 {
                f.write_str(", ")?;
            }
            f.write_str(self.0.path(i))?;
        }
        Ok(())
    }
}

/// Formats the unknown-story error out of line: only a bad name pays for it.
#[cold]
#[inline(never)]
fn no_story(core: &LiveCore, name: &str) -> String {
    format!("no story {name:?} in the playground; it has: {}", StoryPaths(core))
}

/// A story's path as a link takes it: lowercased, with each run of characters that aren't
/// letters or digits (the `/` between group and name, spaces, punctuation) made one `-`, and
/// none at either end. `"Timeline/Send"` is `"timeline-send"` and `"Lists/Many devices"` is
/// `"lists-many-devices"`. Letters outside ASCII are kept, lowercased. The rule won't change,
/// so a link stays good while the story keeps its path. Every lookup by name accepts a slug:
/// `--playground timeline-send`, [`Tx::open_playground_at`] and `Runtime::open_playground`.
pub fn slug(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_alphanumeric() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else {
                out.extend(c.to_lowercase());
            }
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    if out.ends_with('-') { out.pop(); }
    out
}

/// Matches `name` against `scenes` as [`LiveCore::find`] does, logging if none matches.
#[doc(hidden)] pub fn resolve_scene(scenes: &[&'static str], name: &str) -> Option<usize> {
    let exact = |i: &usize| scenes[*i] == name || split(scenes[*i], "").1 == name;
    let loose = |i: &usize| scenes[*i].eq_ignore_ascii_case(name) || split(scenes[*i], "").1.eq_ignore_ascii_case(name);
    let slugged = |i: &usize| slug(scenes[*i]) == name;
    let at = (0..scenes.len()).find(exact).or_else(|| (0..scenes.len()).find(loose)).or_else(|| (0..scenes.len()).find(slugged));
    if at.is_none() { eprintln!("rune: the playground has a trigger, side column or stage for {name:?}, which isn't one of AppSpec::scenes"); }
    at
}

impl LiveCore {
    /// The listed story called `name`: its path or just its name, matching case only if need
    /// be, or its path's [`slug`]. Where two match, the first in the list.
    #[doc(hidden)] pub fn find(&self, name: &str) -> Option<usize> {
        self.find_in(name, &self.order)
    }

    /// [`LiveCore::find`] among `ids`, in order.
    #[doc(hidden)] pub fn find_in(&self, name: &str, ids: &[usize]) -> Option<usize> {
        let exact = |i: &&usize| self.path(**i) == name || self.name(**i) == name;
        let loose = |i: &&usize| self.path(**i).eq_ignore_ascii_case(name) || self.name(**i).eq_ignore_ascii_case(name);
        let slugged = |i: &&usize| slug(self.path(**i)) == name;
        ids.iter().find(exact).or_else(|| ids.iter().find(loose)).or_else(|| ids.iter().find(slugged)).copied()
    }

    /// Resolves `story` and optional `variant` (defaulting to variant `0`) without mutating state.
    #[doc(hidden)] pub fn check_story(&self, story: &str, variant: Option<&str>) -> Result<(usize, usize), String> {
        let Some(idx) = self.find(story) else {
            return Err(no_story(self, story));
        };
        let variant_idx = match variant {
            Some(v) => self.resolve_variant(idx, v)?,
            None => 0,
        };
        Ok((idx, variant_idx))
    }

    /// Checks that story `name` (else the one selected) is there, and picks `variant` of it.
    #[doc(hidden)] pub fn open_at(&mut self, name: Option<&str>, variant: Option<&str>) -> Result<(), String> {
        if let Some(name) = name && self.find(name).is_none() {
            return Err(no_story(self, name));
        }
        match variant {
            Some(variant) => self.pick(name, variant),
            None => Ok(()),
        }
    }

    /// Validates `--playground`/`--variant` at launch and queues the initial open request.
    #[doc(hidden)] pub fn queue_launch(&mut self, open: Option<Option<String>>, variant: Option<String>) -> Result<(), String> {
        if let Some(name) = open {
            self.open_at(name.as_deref(), variant.as_deref())?;
            self.pending.push(Request::Open(name));
        }
        Ok(())
    }

    /// [`Tx::open_playground_at`]'s story, once checked. An app can't stop over a bad link, so
    /// what's wrong is logged: an unknown story opens the list where it was, and a story's
    /// unknown variant opens the story on the variant it was on.
    #[doc(hidden)] pub fn resolve(&mut self, name: &str, variant: Option<&str>) -> Option<String> {
        let Err(e) = self.open_at(Some(name), variant) else { return Some(name.to_owned()) };
        eprintln!("rune: Tx::open_playground_at: {e}");
        self.find(name).map(|_| name.to_owned())
    }

    /// Opens the playground, on story `name` if it's there; open already, it moves there.
    #[doc(hidden)] pub fn open_story(&mut self, name: Option<&str>, ops: &mut dyn SceneOps) {
        let at = name.and_then(|n| self.find(n));
        if !self.open || at.is_some() {
            // Open already on a scene, `select` keeps its stage before replacing it.
            if !self.open { self.open = true; }
            if let Some(i) = at.or(self.folds.start.then_some(self.selected)) { self.reveal(i); }
            self.select(at.unwrap_or(self.selected), ops);
        }
    }
}
