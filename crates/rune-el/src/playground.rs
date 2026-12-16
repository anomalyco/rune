#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
mod inner {

/// What a handler asks of the playground (`Tx::open_playground`, its keys and its controls),
/// applied at the start of the next commit, before the view runs against the new stage.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum Request {
    Open(Option<String>),
    /// [`Tx::open_playground_at`]: a story by path, name or slug, and a variant.
    OpenAt(String, Option<String>),
    Close,
    Toggle,
    Select(usize),
    /// R: the stage's state made again, then its `'r'` trigger.
    Replay,
    /// [`Tx::keep_playground`].
    Keep,
    /// A digit: the open story's variant, by index, made as R makes it.
    Variant(usize),
    Trigger(char),
    Dark(bool),
    Size(usize),
    ReduceMotion(bool),
    /// Picks a stage animation speed preset by index into `time::TIME_SCALES`.
    TimeScale(usize),
    /// Pauses (`true`, `0×`) or resumes (`false`) the stage animation clock.
    Paused(bool),
    /// Advances the paused stage animation clock by one 60 Hz frame at the selected speed.
    StepFrame,
    /// Restores the stage animation speed to `1×` and unpauses.
    ResetTime,
    /// A group's header becomes the list's selection; the stage keeps its story.
    Header(&'static str),
    /// Folds a group (`Some(true)`), unfolds it, or toggles it (`None`).
    Fold(&'static str, Option<bool>),
}

impl Request {
    /// Whether this one changes the stage's state, so handlers built for the old one must go.
    #[doc(hidden)] pub fn swaps_stage(&self) -> bool {
        matches!(self, Request::Open(_) | Request::OpenAt(..) | Request::Close | Request::Toggle | Request::Select(_) | Request::Replay | Request::Variant(_))
    }
}
}
#[cfg(any(feature = "devtools", test))]
impl crate::Tx {
    /// Show [`App::playground`](crate::App::playground) in this window. Without one, or in a
    /// run that doesn't show it (a release build, `RUNE_PLAYGROUND=0`, a headless render
    /// without `--playground`), nothing happens.
    pub fn open_playground(&mut self) {
        self.cold_mut().playground.push(Request::Open(None));
    }

    /// Back to the app from the playground, as its Back button does.
    pub fn close_playground(&mut self) {
        self.cold_mut().playground.push(Request::Close);
    }

    /// Runs [`Playground::keep`] now, with the open scene's stage and the real state, as a
    /// switch would before the stage goes. The stage stays.
    pub fn keep_playground(&mut self) {
        self.cold_mut().playground.push(Request::Keep);
    }

    pub fn toggle_playground(&mut self) {
        self.cold_mut().playground.push(Request::Toggle);
    }
}
#[cfg(any(feature = "devtools", test))]
impl crate::Tx {
    /// Shows [`App::playground`](crate::App::playground) on `story` (its `"Group/Name"` path,
    /// its name, or its path's [`slug`]), on `variant` (by number from 1, or by name) if given,
    /// as `--playground NAME --variant V` does. From `App::on_open_url` a link opens straight
    /// onto the story, at launch too: the hook runs before the first frame, which then shows
    /// the story with no frame of the app first. A story it doesn't have is logged and opens the
    /// list instead; an unknown variant is logged and the story opens as it would without one.
    /// Where the playground doesn't show, nothing happens, as with [`Tx::open_playground`].
    pub fn open_playground_at(&mut self, story: &str, variant: Option<&str>) {
        self.cold_mut().playground.push(Request::OpenAt(story.to_owned(), variant.map(str::to_owned)));
    }

    /// Makes the open story's stage again and runs its `'r'` trigger, as R does. After
    /// [`Tx::open_playground_at`] in the same handler it applies to the story that opens.
    /// With the playground closed, nothing happens.
    pub fn replay_playground(&mut self) {
        self.cold_mut().playground.push(Request::Replay);
    }

    /// Runs the open story's trigger on `key`, as its letter or its side-column button does;
    /// `'r'` is [`Tx::replay_playground`]. A key the story has no trigger on does nothing.
    pub fn playground_trigger(&mut self, key: char) {
        let key = key.to_ascii_lowercase();
        self.cold_mut().playground.push(if key == 'r' { Request::Replay } else { Request::Trigger(key) });
    }
}
#[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test))]
#[doc(hidden)] pub use inner::Request;

#[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), test)))]
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct Request(pub std::convert::Infallible);

#[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test))))]
impl crate::Tx {
    #[doc(hidden)] #[inline(always)] pub fn close_playground(&mut self) {}
    #[doc(hidden)] #[inline(always)] pub fn toggle_playground(&mut self) {}
}

#[cfg(test)] #[path = "playground_tests.rs"] mod tests;
