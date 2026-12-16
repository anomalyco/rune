//! macOS AppKit standard About panel (`orderFrontStandardAboutPanelWithOptions:`).
//!
//! Apps that localize their own UI or run outside a `.app` bundle can replace the macOS app menu's
//! default About item with [`crate::MenuItem::about`] and show AppKit's standard About panel with
//! their own name, version, build, copyright, credits, and icon through [`AboutPanel`].
//!
//! Each field left unset keeps the bundle's default from `Info.plist` (or `Credits.rtf` and the
//! application icon), so `AboutPanel::new().show()` matches AppKit's default About item. Passing
//! an empty string (such as `.build("")`) passes `""` explicitly to AppKit, distinct from unset,
//! keeping AppKit from appending `(CFBundleVersion)` to the version line.

/// Values for macOS AppKit's standard About panel (`orderFrontStandardAboutPanelWithOptions:`).
///
/// Construct with [`AboutPanel::new`] (or [`Default::default`]), set any fields to override, and
/// call [`AboutPanel::show`] from the main thread (typically inside a [`crate::MenuItem::about`]
/// action). Any unset field keeps AppKit's default from the bundle.
///
/// ```no_run
/// # use rune::{AboutPanel, App, AppSpec, MenuItem, el};
/// # struct State { version: String, copyright: String }
/// # const ICON_PNG: &[u8] = &[];
/// let spec = AppSpec::new(
///     "Demo",
///     (400.0, 300.0),
///     || State { version: "Version 2.1".into(), copyright: "© 2026 Demo".into() },
///     |_, _| el(),
/// );
/// let _app = App::new(spec).menu_item(MenuItem::about("About Demo", |state: &mut State, _| {
///     let panel = AboutPanel::new()
///         .name("Demo")
///         .version(state.version.as_str())
///         .build("")
///         .copyright(state.copyright.as_str())
///         .credits("Built with Rune.")
///         .icon(ICON_PNG);
///     if let Err(error) = panel.show() {
///         eprintln!("no About panel: {error}");
///     }
/// }));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AboutPanel {
    name: Option<String>,
    version: Option<String>,
    build: Option<String>,
    copyright: Option<String>,
    credits: Option<String>,
    icon: Option<Vec<u8>>,
}

impl AboutPanel {
    /// Creates an empty panel specification that keeps every default from the app bundle.
    pub fn new() -> Self {
        super::register_native_menu();
        Self::default()
    }

    /// Overrides the application name (`NSAboutPanelOptionApplicationName`, replacing
    /// `CFBundleName`).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Overrides the marketing version line (`NSAboutPanelOptionApplicationVersion`, replacing
    /// `CFBundleShortVersionString`). AppKit prefixes `"Version "` when the string looks like a
    /// number and shows non-numeric strings (such as localized labels like `"Sürüm 2.1"`) as-is.
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    /// Overrides the build version (`NSAboutPanelOptionVersion`, replacing `CFBundleVersion`).
    /// Passing `""` explicitly tells AppKit to omit `(CFBundleVersion)` instead of falling back to
    /// `Info.plist`.
    pub fn build(mut self, build: impl Into<String>) -> Self {
        self.build = Some(build.into());
        self
    }

    /// Overrides the copyright line (AppKit's `"Copyright"` key, replacing
    /// `NSHumanReadableCopyright`).
    pub fn copyright(mut self, copyright: impl Into<String>) -> Self {
        self.copyright = Some(copyright.into());
        self
    }

    /// Overrides the scrollable credits text (`NSAboutPanelOptionCredits`, replacing `Credits.rtf`
    /// / `Credits.rtfd` / `Credits.html`) with plain text styled in the panel's small system font
    /// and adaptive label color.
    pub fn credits(mut self, credits: impl Into<String>) -> Self {
        self.credits = Some(credits.into());
        self
    }

    /// Overrides the application icon (`NSAboutPanelOptionApplicationIcon`) with encoded image
    /// bytes in any format AppKit's `NSImage` reads (PNG, TIFF, `.icns`), matching
    /// [`crate::set_app_icon`].
    pub fn icon(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.icon = Some(bytes.into());
        self
    }

    /// Shows AppKit's standard About panel with these values, or brings it to the front with the
    /// updated values if it is already open.
    ///
    /// Returns an error:
    /// - off the main thread on macOS,
    /// - when [`AboutPanel::icon`] holds bytes AppKit cannot decode as an image (without opening
    ///   the panel), and
    /// - on every platform other than macOS, where there is no standard About panel.
    pub fn show(&self) -> Result<(), String> {
        #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
        {
            macos::show(self)
        }
        #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
        {
            Err("AboutPanel::show is only supported on macOS".into())
        }
    }

    /// Builds the ordered AppKit option entries for this panel. Pure, so tests on every platform
    /// can verify exact key mapping and explicit empty-string preservation without AppKit.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn plan(&self) -> Vec<(AboutOptionKey, OptionValue<'_>)> {
        let mut entries = Vec::with_capacity(6);
        if let Some(name) = self.name.as_deref() {
            entries.push((AboutOptionKey::ApplicationName, OptionValue::String(name)));
        }
        if let Some(version) = self.version.as_deref() {
            entries.push((AboutOptionKey::ApplicationVersion, OptionValue::String(version)));
        }
        if let Some(build) = self.build.as_deref() {
            entries.push((AboutOptionKey::Version, OptionValue::String(build)));
        }
        if let Some(copyright) = self.copyright.as_deref() {
            entries.push((AboutOptionKey::Copyright, OptionValue::String(copyright)));
        }
        if let Some(credits) = self.credits.as_deref() {
            entries.push((AboutOptionKey::Credits, OptionValue::AttributedString(credits)));
        }
        if let Some(icon) = self.icon.as_deref() {
            entries.push((AboutOptionKey::ApplicationIcon, OptionValue::Image(icon)));
        }
        entries
    }
}

/// AppKit dictionary keys accepted by `-[NSApplication orderFrontStandardAboutPanelWithOptions:]`.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AboutOptionKey {
    /// `NSAboutPanelOptionApplicationName` (`"ApplicationName"`).
    ApplicationName,
    /// `NSAboutPanelOptionApplicationVersion` (`"ApplicationVersion"`).
    ApplicationVersion,
    /// `NSAboutPanelOptionVersion` (`"Version"`).
    Version,
    /// Documented AppKit `"Copyright"` key (AppKit declares no `NSAboutPanelOptionCopyright`
    /// constant).
    Copyright,
    /// `NSAboutPanelOptionCredits` (`"Credits"`).
    Credits,
    /// `NSAboutPanelOptionApplicationIcon` (`"ApplicationIcon"`).
    ApplicationIcon,
}

#[cfg(test)]
impl AboutOptionKey {
    pub(crate) const fn key_name(self) -> &'static str {
        match self {
            Self::ApplicationName => "ApplicationName",
            Self::ApplicationVersion => "ApplicationVersion",
            Self::Version => "Version",
            Self::Copyright => "Copyright",
            Self::Credits => "Credits",
            Self::ApplicationIcon => "ApplicationIcon",
        }
    }
}

/// Typed payload paired with an [`AboutOptionKey`] before conversion to Foundation/AppKit objects.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionValue<'a> {
    String(&'a str),
    AttributedString(&'a str),
    Image(&'a [u8]),
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use super::{AboutOptionKey, AboutPanel, OptionValue};
    use rune_objc::app_kit::{
        NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName,
        NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionCredits,
        NSAboutPanelOptionVersion, NSApplication, NSColor, NSFont, NSFontAttributeName,
        NSForegroundColorAttributeName,
    };
    use rune_objc::foundation::{NSAttributedString, NSDictionary, NSThread};
    use rune_objc::{AnyObject, NSString, Retained, autoreleasepool};

    fn option_key(key: AboutOptionKey, copyright_key: &NSString) -> *const AnyObject {
        // SAFETY: Every `NSAboutPanelOption*` static is an immutable AppKit `NSString * const`
        // global exported by AppKit; `"Copyright"` has no static symbol and is documented by
        // AppKit as the literal string key `"Copyright"`.
        unsafe {
            match key {
                AboutOptionKey::ApplicationName => NSAboutPanelOptionApplicationName,
                AboutOptionKey::ApplicationVersion => NSAboutPanelOptionApplicationVersion,
                AboutOptionKey::Version => NSAboutPanelOptionVersion,
                AboutOptionKey::Copyright => copyright_key.as_objc_ptr(),
                AboutOptionKey::Credits => NSAboutPanelOptionCredits,
                AboutOptionKey::ApplicationIcon => NSAboutPanelOptionApplicationIcon,
            }
        }
    }

    fn credits_attributed_string(text: &str) -> Retained<NSAttributedString> {
        let font = NSFont::system_font_of_size(NSFont::small_system_font_size());
        let color = NSColor::label_color();
        // SAFETY: `NSFontAttributeName` and `NSForegroundColorAttributeName` are immutable static
        // AppKit attribute-key constants, and `font` / `color` match their documented value types.
        let attrs = unsafe {
            NSDictionary::from_pairs(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font.as_objc_ptr().cast_const(), color.as_objc_ptr().cast_const()],
            )
        };
        let string = NSString::from_str(text);
        // SAFETY: `string` is a live `NSString`, and `attrs` holds valid `NSAttributedStringKey`
        // -> object entries matching AppKit's expected types.
        unsafe { NSAttributedString::with_string_attributes(&string, Some(&attrs)) }
    }

    pub(super) fn build_options_dictionary(
        panel: &AboutPanel,
    ) -> Result<Retained<NSDictionary>, String> {
        let entries = panel.plan();
        if entries.is_empty() {
            return Ok(NSDictionary::new());
        }
        let copyright_key = NSString::from_str("Copyright");
        let mut keys: Vec<*const AnyObject> = Vec::with_capacity(entries.len());
        let mut values: Vec<Retained<AnyObject>> = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let object: Retained<AnyObject> = match value {
                OptionValue::String(text) => NSString::from_str(text).into_retained(),
                OptionValue::AttributedString(text) => {
                    // SAFETY: `NSAttributedString` is an Objective-C subclass of `NSObject`.
                    unsafe { credits_attributed_string(text).cast::<AnyObject>() }
                }
                OptionValue::Image(bytes) => {
                    let image = crate::platform::app_icon::decode(bytes).ok_or_else(|| {
                        "AboutPanel::show: the icon bytes aren't an image AppKit reads".to_owned()
                    })?;
                    // TODO(rune-objc): remove bridge once platform::app_icon migrates
                    let raw = objc2::rc::Retained::into_raw(image).cast::<AnyObject>();
                    // SAFETY: `objc2::rc::Retained::into_raw` transfers a non-null `+1` owned
                    // `NSImage *`; `Retained::from_retained` adopts that retain count.
                    unsafe { Retained::from_retained(raw) }.expect("NSImage pointer was non-null")
                }
            };
            keys.push(option_key(key, &copyright_key));
            values.push(object);
        }
        let value_ptrs: Vec<*const AnyObject> =
            values.iter().map(|v| v.as_ptr().cast_const()).collect();
        // SAFETY: Every pointer in `keys` and `value_ptrs` is non-null and kept alive by AppKit
        // statics, `copyright_key`, or `values` for the duration of `from_pairs`, and every key
        // is an `NSString` conforming to `NSCopying`.
        Ok(unsafe { NSDictionary::from_pairs(&keys, &value_ptrs) })
    }

    pub(super) fn show(panel: &AboutPanel) -> Result<(), String> {
        if !NSThread::is_main_thread() {
            return Err("AboutPanel::show must be called on the main thread".to_owned());
        }
        autoreleasepool(|| {
            let options = build_options_dictionary(panel)?;
            // SAFETY: `NSThread::is_main_thread()` confirmed main-thread execution above.
            let app = unsafe { NSApplication::shared_application() };
            // SAFETY: Main thread; `options` contains only valid `NSAboutPanelOptionKey` entries
            // with values matching AppKit's documented types.
            unsafe { app.order_front_standard_about_panel_with_options(&options) };
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "about_panel_tests.rs"]
mod tests;
