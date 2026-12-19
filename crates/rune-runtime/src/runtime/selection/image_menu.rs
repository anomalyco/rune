//! Opt-in image context menu ([`ImageMenu`], [`El::image_menu`]): Save Image As…, Copy Image,
//! and Copy Image Address.
//!
//! No image element gets a menu by default because `El::pixels` / `El::pixels_fit` also draw
//! icons, avatars and chrome. Opt in per element with [`El::image_menu`]; the item list goes
//! through the same pure [`build_context_menu`](super::link_menu::build_context_menu) function
//! and unified `Popups` queue as links and selectable text.
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(any(test, feature = "test-helpers"))]
use super::link_menu::ImageMenuTarget;
use super::link_menu::{ContextMenuTarget, build_context_menu};
use super::*;

#[cfg(any(not(target_arch = "wasm32"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod file_name;
#[cfg(any(not(target_arch = "wasm32"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use file_name::*;

/// Maximum source file size copied by `Save Image As…` (256 MiB, matching `rune-image`'s
/// `MAX_ALLOC`).
#[cfg(not(target_arch = "wasm32"))]
const MAX_SAVE_FILE_BYTES: u64 = 256 * 1024 * 1024;

pub use rune_el::runtime::image_menu::ImageMenu;
#[doc(hidden)] pub use rune_el::runtime::image_menu::SaveSource;

#[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
type SaveSeam = Box<dyn FnMut(SaveSource, PathBuf)>;

#[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
rune_core::tls::thread_local! {
    static SAVE_SEAM: std::cell::RefCell<Option<SaveSeam>> = std::cell::RefCell::new(None);
}

#[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub struct SaveSeamGuard;

#[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
impl Drop for SaveSeamGuard {
    fn drop(&mut self) {
        SAVE_SEAM.with(|s| *s.borrow_mut() = None);
    }
}

/// Intercepts `Save Image As…` writes in tests so headless tests never touch the filesystem.
#[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn intercept_saves(f: impl FnMut(SaveSource, PathBuf) + 'static) -> SaveSeamGuard {
    SAVE_SEAM.with(|s| *s.borrow_mut() = Some(Box::new(f)));
    SaveSeamGuard
}

/// Writes original bytes or copies a regular source file verbatim off the UI thread.
#[cfg(not(target_arch = "wasm32"))]
fn write_saved_image(source: SaveSource, dest: PathBuf) {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        let handled = SAVE_SEAM.with(|s| {
            if let Some(hook) = s.borrow_mut().as_mut() {
                hook(source.clone(), dest.clone());
                true
            } else {
                false
            }
        });
        if handled {
            return;
        }
    }
    let dest_err = dest.clone();
    if let Err(err) = rune_core::task::spawn("rune-save-image", move || {
        if let Err(err) = write_saved_image_sync(&source, &dest) {
            eprintln!("rune: save image to {}: {err}", dest.display());
        }
    }) {
        eprintln!("rune: spawn save image for {}: {err}", dest_err.display());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn write_saved_image_sync(source: &SaveSource, dest: &Path) -> std::io::Result<()> {
    use std::io::Read;
    match source {
        SaveSource::Bytes(bytes) => std::fs::write(dest, bytes),
        SaveSource::Path(src) => {
            let meta = std::fs::metadata(src)?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "source image path is not a regular file",
                ));
            }
            if meta.len() > MAX_SAVE_FILE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "source image file exceeds 256 MiB limit",
                ));
            }
            let file = std::fs::File::open(src)?;
            let fmeta = file.metadata()?;
            if !fmeta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "source image path is not a regular file",
                ));
            }
            let mut out = Vec::with_capacity(fmeta.len().min(MAX_SAVE_FILE_BYTES) as usize);
            file.take(MAX_SAVE_FILE_BYTES + 1).read_to_end(&mut out)?;
            if out.len() as u64 > MAX_SAVE_FILE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "source image file exceeds 256 MiB limit",
                ));
            }
            std::fs::write(dest, &out)
        }
    }
}

impl RuntimeCore {
    /// Whether node `i` carries an opt-in [`El::image_menu`](crate::El::image_menu).
    #[inline]
    #[doc(hidden)] pub fn has_image_menu(&self, i: usize) -> bool {
        self.tree.nodes[i].vis.cold.get().is_some_and(|c| c.image_menu.is_some())
    }

    /// Nearest allowed link enclosing node `i` (an `El::href` on `i` or an ancestor with a valid
    /// openable URL), for linked images: `(url, on_press)`.
    fn enclosing_href_link(&self, i: usize) -> Option<(String, Option<crate::el::PressFn>)> {
        std::iter::successors(Some(i), |&j| self.tree.nodes[j].parent())
            .take_while(|&j| self.allowed(j) && !self.subtree_exiting(j))
            .find_map(|j| {
                let n = &self.tree.nodes[j];
                if self.node_disabled(j) { return None; }
                let raw = n.a11y.more.as_deref()?.href.as_deref()?;
                let url = crate::open_url::check(raw).ok()?;
                Some((url, n.handlers.on_press.clone()))
            })
    }

    /// Opens the opt-in image context menu for node `path` at `(x, y)`, composing with any
    /// enclosing link (in browser order: link items, separator, image items) and selectable text.
    /// Returns `false` when node `path` has an explicit `on_secondary_press` or no `image_menu`.
    #[doc(hidden)] pub fn open_image_menu_at_impl(
        &mut self,
        app: &dyn ViewDriver,
        path: &str,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(i) = self.live(path) else { return false };
        if self.node_disabled(i) { return false; }
        let n = &self.tree.nodes[i];
        if n.handlers.on_secondary_press.is_some() { return false; }
        let Some(img_menu) = n.vis.cold.get().and_then(|c| c.image_menu.clone()) else {
            return false;
        };
        let link = self.enclosing_href_link(i);
        let selectable = self.is_selectable(i);
        let (text, html) = selectable.then(|| self.copy_content(app)).flatten().map_or((None, None), |(t, h)| (Some(t), h));
        let can_save = !cfg!(target_arch = "wasm32");
        let img_target = img_menu.target(can_save);
        let Some(menu) = build_context_menu(ContextMenuTarget {
            has_link: link.is_some(),
            has_on_link: link.as_ref().is_some_and(|(_, p)| p.is_some()),
            image: Some(img_target),
            selectable,
            copy_enabled: text.is_some(),
        }) else { return false };
        let address = img_menu.valid_address().map(str::to_owned);
        let image = img_menu.image.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let save_info = img_menu.save.clone().map(|source| {
            let (name, ext) = suggested_file_name(
                img_menu.file_name.as_deref(),
                Some(&source),
                address.as_deref(),
            );
            (source, name, ext)
        });
        log_event!(self, "image menu {path}");
        let copy_text = text.clone();
        let link_url = link.as_ref().map(|(url, _)| url.clone());
        let outcome = self.queue_selection_menu(
            app,
            Some(i),
            menu,
            (x, y),
            link_url,
            true,
            copy_text,
            move |states, picked, tx| match picked {
                "open-link" => {
                    if let Some((_, Some(press))) = link {
                        press(states, tx);
                    }
                }
                "copy-link" => {
                    if let Some((url, _)) = link {
                        tx.copy(url);
                    }
                }
                "copy-image" => {
                    tx.copy_image_any(&image, |res, tx| {
                        if let Err(err) = res && !matches!(err, crate::CopyImageError::Superseded) {
                            eprintln!("rune: copy image: {err}");
                            tx.announce(format!("Couldn't copy image: {err}"), crate::LiveRegion::Assertive);
                        }
                    });
                }
                "copy-image-address" => {
                    if let Some(url) = address {
                        tx.copy(url);
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                "save-image-as" => {
                    if let Some((source, name, ext)) = save_info {
                        let (filter_name, exts) = save_filter(ext);
                        let options = crate::FileDialogOptions {
                            title: crate::labels::label(crate::Label::SaveImageAs),
                            file_name: Some(name),
                            ..Default::default()
                        }.filter(filter_name, exts);
                        tx.save_file_any(options, move |result, tx| match result {
                            Ok(Some(dest)) => write_saved_image(source, dest),
                            Ok(None) => {}
                            Err(err) => {
                                eprintln!("rune: save image dialog: {err}");
                                tx.announce(format!("Couldn't save image: {err}"), crate::LiveRegion::Assertive);
                            }
                        });
                    }
                }
                "copy" => {
                    if let Some(text) = text {
                        tx.copy_text_or_html(text, html);
                    }
                }
                _ => {}
            },
        );
        !matches!(outcome, menu::SelectionMenuOutcome::Empty)
    }
}
