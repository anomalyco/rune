//! iOS Large Content Viewer (`UILargeContentViewerInteraction`) metadata for fixed-height bar
//! and toolbar controls that cannot grow with Dynamic Type.

use std::borrow::Cow;

use crate::El;
use crate::text::IconSource;

/// Metadata shown by the iOS Large Content Viewer (`UILargeContentViewerInteraction`) when a user
/// at accessibility Dynamic Type sizes long-presses a fixed-height bar, tab, or toolbar element
/// ([`El::large_content`](crate::El::large_content)).
///
/// Stored behind `ElRare` / `NodeRare` so elements without it add zero bytes to `El` and `Node`
/// and allocate no cold storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeContentSpec {
    title: Option<Cow<'static, str>>,
    icon: Option<IconSource>,
}

impl LargeContentSpec {
    /// Creates a Large Content Viewer specification from an optional title (empty strings normalize
    /// to `None`) and optional icon.
    pub fn new(title: impl Into<String>, icon: Option<IconSource>) -> Self {
        let s = title.into();
        let title = if s.is_empty() { None } else { Some(Cow::Owned(s)) };
        Self { title, icon }
    }

    /// Creates a Large Content Viewer specification from a `'static` title string without copying.
    #[inline]
    pub const fn from_static(title: &'static str, icon: Option<IconSource>) -> Self {
        let title = if title.is_empty() {
            None
        } else {
            Some(Cow::Borrowed(title))
        };
        Self { title, icon }
    }

    /// The HUD title text, or `None` when empty or unset.
    #[inline]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The optional vector icon displayed in the HUD, or `None` when unset.
    #[inline]
    pub fn icon(&self) -> Option<&IconSource> {
        self.icon.as_ref()
    }

    /// Returns `true` when neither a title nor an icon is set.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.icon.is_none()
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        let title_bytes = match self.title.as_ref() {
            Some(Cow::Owned(s)) => s.capacity(),
            _ => 0,
        };
        size_of::<Self>().saturating_add(title_bytes)
    }
}

impl El {
    /// Attaches iOS Large Content Viewer (`UILargeContentViewerInteraction`) metadata to this
    /// element for fixed-height bar, tab, or toolbar controls that cannot grow with Dynamic Type.
    ///
    /// On iOS 13+ when accessibility text sizes are active
    /// ([`Cx::large_content_viewer_enabled`](crate::Cx::large_content_viewer_enabled)), holding a
    /// finger on this element displays UIKit's enlarged HUD with `title` and optional `icon`, and
    /// lifting the finger on the item activates its [`El::on_press`](Self::on_press) handler
    /// (matching native `UITabBar` and `UINavigationBar`). No-op on non-iOS platforms.
    ///
    /// Passing an empty `title` and `None` clears any previously attached spec without allocating
    /// cold storage when unset.
    ///
    /// ```
    /// # use rune::{el, text};
    /// let tab = el()
    ///     .key("home-tab")
    ///     .role("tab")
    ///     .size(64.0, 48.0)
    ///     .large_content("Home", None)
    ///     .child(text("Home"));
    /// assert_eq!(tab.large_content_ref().and_then(|s| s.title()), Some("Home"));
    /// ```
    pub fn large_content(self, title: impl Into<String>, icon: Option<IconSource>) -> Self {
        self.large_content_spec(LargeContentSpec::new(title, icon))
    }

    /// Attaches an existing [`LargeContentSpec`] without cloning its title (preserving borrowed
    /// `'static` titles created with [`LargeContentSpec::from_static`]).
    ///
    /// Passing an empty spec clears any previously attached spec without allocating cold storage
    /// when unset.
    pub fn large_content_spec(mut self, spec: LargeContentSpec) -> Self {
        if spec.is_empty() {
            if let Some(rare) = self.cold.rare_get_mut_if_some() {
                rare.large_content = None;
            }
            return self;
        }
        self.cold_mut().rare.large_content = Some(Box::new(spec));
        self
    }

    /// The iOS Large Content Viewer specification set by [`El::large_content`] or
    /// [`El::large_content_spec`], or `None` if unset.
    #[inline]
    pub fn large_content_ref(&self) -> Option<&LargeContentSpec> {
        self.cold
            .rare_get()
            .and_then(|r| r.large_content.as_deref())
    }
}