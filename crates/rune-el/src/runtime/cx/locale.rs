//! System locale, preferred languages, and 12/24-hour clock accessors on [`Cx`].
use super::*;

impl CxCore {
    #[doc(hidden)] pub fn system_languages(&self) -> &[String] {
        match &self.system_languages {
            Some(langs) => langs,
            None => crate::platform::languages::cached(),
        }
    }

    #[doc(hidden)] pub fn locale(&self) -> Option<&str> {
        self.system_languages().first().map(String::as_str)
    }

    #[doc(hidden)] pub fn system_hour_cycle(&self) -> crate::HourCycle {
        self.system_hour_cycle.unwrap_or_else(crate::platform::hour_cycle::cached)
    }

    #[doc(hidden)] pub fn uses_24_hour_time(&self) -> bool {
        self.system_hour_cycle().is_24_hour()
    }
}

impl<S> Cx<S> {
    /// The user's preferred languages as BCP 47 tags (RFC 5646), most preferred first (for
    /// example `["ar-EG", "en-US"]`). Queries the platform lazily on first read
    /// (`HKCU\Control Panel\International\User Profile\Languages` with
    /// `GetUserPreferredUILanguages` fallback and live `WM_SETTINGCHANGE` `"Intl"` updates on
    /// Windows, `NSLocale.preferredLanguages` on macOS/iOS, `navigator.languages` on web, and
    /// POSIX `LANGUAGE`/`LC_ALL`/`LC_MESSAGES`/`LANG` elsewhere), performing no work before the
    /// first frame. To read the OS list before a `Cx` or window exists (or on a background
    /// thread), call [`rune::system_languages`](crate::system_languages). Tests and hosts can
    /// override the list with [`Runtime::set_languages`](crate::Runtime::set_languages).
    ///
    /// ```
    /// use std::cell::RefCell;
    /// use std::rc::Rc;
    /// use rune::{Env, Runtime, el};
    ///
    /// let seen = Rc::new(RefCell::new(Vec::new()));
    /// let mut rt = Runtime::new(
    ///     seen.clone(),
    ///     |out: &Rc<RefCell<Vec<String>>>, cx| {
    ///         *out.borrow_mut() = cx.system_languages().to_vec();
    ///         el()
    ///     },
    ///     (200.0, 100.0),
    ///     Env::default(),
    /// );
    /// rt.set_languages(["ar-EG", "en-US"]);
    /// rt.frame(0.0);
    /// assert_eq!(*seen.borrow(), vec!["ar-EG", "en-US"]);
    /// ```
    #[inline(always)]
    pub fn system_languages(&self) -> &[String] { self.core.system_languages() }

    /// The user's primary preferred language tag (`Self::system_languages().first()`), as a
    /// BCP 47 tag (RFC 5646), or `None` when none is configured. Useful for deriving layout
    /// direction or passing to [`rune::text::set_language`](crate::text::set_language).
    ///
    /// ```
    /// use std::cell::RefCell;
    /// use std::rc::Rc;
    /// use rune::{Env, Runtime, el};
    ///
    /// let seen = Rc::new(RefCell::new(None));
    /// let mut rt = Runtime::new(
    ///     seen.clone(),
    ///     |out: &Rc<RefCell<Option<String>>>, cx| {
    ///         *out.borrow_mut() = cx.locale().map(str::to_owned);
    ///         el()
    ///     },
    ///     (200.0, 100.0),
    ///     Env::default(),
    /// );
    /// rt.set_languages(["ar-EG", "en-US"]);
    /// rt.frame(0.0);
    /// assert_eq!(seen.borrow().as_deref(), Some("ar-EG"));
    /// ```
    #[inline(always)]
    pub fn locale(&self) -> Option<&str> { self.core.locale() }

    /// The user's system 12-hour vs. 24-hour clock preference (refreshed on live OS settings
    /// changes; override with [`Runtime::set_system_hour_cycle`](crate::Runtime::set_system_hour_cycle)).
    ///
    /// ```
    /// # use std::{cell::Cell, rc::Rc};
    /// # use rune::{Env, HourCycle, Runtime, el};
    /// let seen = Rc::new(Cell::new(HourCycle::H24));
    /// let mut rt = Runtime::new(seen.clone(), |o: &Rc<Cell<HourCycle>>, cx| { o.set(cx.system_hour_cycle()); el() }, (200.0, 100.0), Env::default());
    /// rt.set_system_hour_cycle(HourCycle::H12);
    /// rt.frame(0.0);
    /// assert_eq!(seen.get(), HourCycle::H12);
    /// ```
    #[inline(always)]
    pub fn system_hour_cycle(&self) -> crate::HourCycle { self.core.system_hour_cycle() }

    /// Shorthand for `self.system_hour_cycle().is_24_hour()`.
    #[inline(always)]
    pub fn uses_24_hour_time(&self) -> bool { self.core.uses_24_hour_time() }
}
