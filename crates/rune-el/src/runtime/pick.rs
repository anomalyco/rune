//! Point picking (`Runtime::element_at`, `elements_at`, `*_with`, `*_in`, `contains`) and
//! picking options (`Pick`, `Picked`).
use super::node_pack::{NodeKey, NodePath};

/// An element [`Runtime::element_at`] found.
///
/// `PartialEq` and `Eq` compare element identity (`path` and `key`), ignoring the queried
/// geometry (`rect` and `local`) and attached data.
#[derive(Clone)]
pub struct Picked {
    #[doc(hidden)] pub path: NodePath,
    #[doc(hidden)] pub key: NodeKey,
    #[doc(hidden)] pub rect: [f32; 4],
    #[doc(hidden)] pub local: [f32; 2],
    /// [`El::data`] values from the picked element up to the root, nearest first.
    #[doc(hidden)] pub data: Vec<crate::el::data::ElData>,
}

impl std::fmt::Debug for Picked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picked")
            .field("path", &self.path.as_str())
            .field("key", &self.key.as_deref())
            .field("rect", &self.rect)
            .field("local", &self.local)
            .field("data", &self.data.len())
            .finish()
    }
}

impl PartialEq for Picked {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.key == other.key
    }
}

impl Eq for Picked {}

/// Options for [`Runtime::element_at_with`] and its siblings. Fields are private, so options can
/// be added without breaking callers; `Pick::default()` is [`Runtime::element_at`]'s behaviour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pick {
    #[doc(hidden)] pub transparent: bool,
    #[doc(hidden)] pub interactive: bool,
    #[doc(hidden)] pub drop_targets: bool,
}

impl Pick {
    pub fn new() -> Self { Self::default() }

    /// Also find elements whose own or inherited opacity is 0, as a design canvas does to
    /// select an invisible layer. Exiting elements are skipped either way, and so are hidden
    /// or unmounted ones.
    ///
    /// Has no effect when [`Pick::interactive`] or [`Pick::drop_targets`] is set, because those
    /// query the frame's live hit-test lists and elements at opacity 0 take no input.
    pub fn transparent(mut self, on: bool) -> Self {
        self.transparent = on;
        self
    }

    /// Only find interactive hit targets — elements that receive pointer, press, drag, focus,
    /// or selectable-text input on the last frame — skipping passive layers, [`El::inert`]
    /// subtrees, elements behind an active modal, and fully transparent elements that take no
    /// input.
    ///
    /// Combined with [`Pick::drop_targets`], matches either an interactive hit target or a
    /// drop target, whichever painted topmost.
    ///
    /// ```
    /// use rune::{Env, Pick, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 40.0)
    ///         .child(el().key("row").size(200.0, 40.0).on_press(|_: &mut ()| {}))
    ///         .child(el().key("layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))),
    ///     (200.0, 40.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let hit = rt.element_at_with(50.0, 20.0, Pick::new().interactive(true)).unwrap();
    /// assert_eq!(hit.key(), Some("row"));
    /// ```
    pub fn interactive(mut self, on: bool) -> Self {
        self.interactive = on;
        self
    }

    /// Only find drop targets (elements with [`El::on_drop_files`] or drop callbacks/observers),
    /// skipping passive layers, [`El::inert`] subtrees, elements behind an active modal, and
    /// fully transparent elements that take no drops.
    ///
    /// Combined with [`Pick::interactive`], matches either an interactive hit target or a
    /// drop target, whichever painted topmost.
    ///
    /// ```
    /// use rune::{Env, Pick, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 40.0)
    ///         .child(el().key("zone").size(200.0, 40.0).on_drop_files(|_: &mut (), _, _| {}))
    ///         .child(el().key("layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))),
    ///     (200.0, 40.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let hit = rt.element_at_with(50.0, 20.0, Pick::new().drop_targets(true)).unwrap();
    /// assert_eq!(hit.key(), Some("zone"));
    /// ```
    pub fn drop_targets(mut self, on: bool) -> Self {
        self.drop_targets = on;
        self
    }
}

impl Picked {
    /// Its path in the element tree (as [`ElementInfo::path`]).
    pub fn path(&self) -> &str { self.path.as_str() }

    /// Its key ([`El::key`]), if it has one.
    pub fn key(&self) -> Option<&str> { self.key.as_deref() }

    /// Its drawn rect `[x, y, w, h]` in window points as of the last frame (as
    /// [`ElementInfo::rect`]).
    ///
    /// ```
    /// use rune::{Env, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 100.0).padding(10.0)
    ///         .child(el().key("box").size(80.0, 30.0)),
    ///     (200.0, 100.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let hit = rt.element_at(25.0, 20.0).unwrap();
    /// assert_eq!(hit.rect(), [10.0, 10.0, 80.0, 30.0]);
    /// ```
    pub fn rect(&self) -> [f32; 4] { self.rect }

    /// The queried point in this element's own layout points: from its top-left as drawn,
    /// divided by its drawn scale, following scrolling, [`El::scale`], [`El::rotate`], and
    /// live transforms — matching [`PointerEvent`] local coordinates.
    ///
    /// ```
    /// use rune::{Env, Runtime, col, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 100.0).padding(10.0)
    ///         .child(el().key("box").size(80.0, 30.0)),
    ///     (200.0, 100.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let hit = rt.element_at(25.0, 20.0).unwrap();
    /// assert_eq!(hit.local(), [15.0, 10.0]);
    /// ```
    pub fn local(&self) -> [f32; 2] { self.local }

    /// The nearest value of type `T` attached with [`El::data`] to this element or one of its
    /// ancestors, as of the last frame. `None` when nothing on the hit path holds a `T`.
    ///
    /// ```
    /// use rune::{Env, Pick, Runtime, col, el};
    ///
    /// struct Zone(&'static str);
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), _| col().size(200.0, 40.0).data(Zone("window"))
    ///         .child(el().data(Zone("row")).size(200.0, 20.0).on_press(|_: &mut ()| {}))
    ///         .child(el().key("layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))),
    ///     (200.0, 40.0),
    ///     Env::new(true, 1.0),
    /// );
    /// rt.frame(0.0);
    /// let row = rt.element_at_with(10.0, 10.0, Pick::new().interactive(true)).unwrap();
    /// assert_eq!(row.data::<Zone>().map(|z| z.0), Some("row"));
    /// let layer = rt.element_at(10.0, 30.0).unwrap();
    /// assert_eq!(layer.data::<Zone>().map(|z| z.0), Some("window"));
    /// assert!(layer.data::<u32>().is_none());
    /// ```
    pub fn data<T: std::any::Any>(&self) -> Option<&T> {
        self.data.iter().find_map(|d| d.downcast_ref::<T>())
    }
}
