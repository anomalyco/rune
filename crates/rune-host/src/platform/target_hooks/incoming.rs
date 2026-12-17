//! Type-erased incoming shell-delivery sinks handed from `target_hooks::{android, ios}` to
//! `open_url::incoming` without pulling `open_url` into `rune-host`.

use std::path::PathBuf;
use std::sync::Arc;

use crate::app::service::{ServiceListening, Sink};
use crate::app::{App, SharedCore};

/// Non-generic incoming link, file, launch-arg, Spotlight, share, and service subscriptions
/// extracted from an [`App`] while its state type `S` is still known.
#[doc(hidden)] pub struct MobileIncomingSinks {
    #[doc(hidden)] pub shared_core: Arc<SharedCore>,
    #[doc(hidden)] pub urls: Option<Sink<String>>,
    #[doc(hidden)] pub files: Option<Sink<Vec<PathBuf>>>,
    #[doc(hidden)] pub args: bool,
    #[doc(hidden)] pub spotlight: bool,
    #[doc(hidden)] pub shares: bool,
    #[doc(hidden)] pub services: Option<ServiceListening>,
}

impl MobileIncomingSinks {
    #[doc(hidden)] pub fn from_app<S: 'static>(app: &App<S>) -> Self {
        let urls = app.on_open_url.map(|hook| -> Sink<String> {
            let handle = app.handle();
            Arc::new(move |url: String| {
                handle.update(move |s, tx| {
                    #[cfg(feature = "hot")]
                    crate::app::tooling_hooks::patched_or_original!(
                        "on_open_url",
                        hook,
                        s,
                        url.as_str(),
                        tx
                    );
                    #[cfg(not(feature = "hot"))]
                    hook(s, &url, tx);
                });
            })
        });
        let files = app.on_open_files.map(|hook| -> Sink<Vec<PathBuf>> {
            let handle = app.handle();
            Arc::new(move |paths: Vec<PathBuf>| {
                handle.update(move |s, tx| {
                    #[cfg(feature = "hot")]
                    crate::app::tooling_hooks::patched_or_original!(
                        "on_open_files",
                        hook,
                        s,
                        paths.as_slice(),
                        tx
                    );
                    #[cfg(not(feature = "hot"))]
                    hook(s, &paths, tx);
                });
            })
        });
        Self {
            shared_core: app.shared.core.clone(),
            urls,
            files,
            args: app.on_open_args.is_some(),
            spotlight: app.on_spotlight_open.is_some(),
            shares: app.on_share.is_some(),
            services: crate::app::service::listen(app),
        }
    }
}
