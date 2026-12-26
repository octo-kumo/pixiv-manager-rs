//! Clipboard formats GPUI does not export. GPUI writes only text on Linux and
//! ignores file entries elsewhere, so copied files go through `arboard`.

use std::{cell::RefCell, path::PathBuf};

thread_local! {
    // On X11 the owning process serves the selection after the copy returns,
    // so the handle must outlive the call. The UI thread lives until exit,
    // when the handle passes the data to a clipboard manager.
    static CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

/// Put `paths` on the clipboard as a file list (`text/uri-list` on Linux,
/// `CF_HDROP` on Windows, file URLs on macOS) so file managers and chat apps
/// paste the files themselves.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Nothing to copy".into());
    }
    CLIPBOARD.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot =
                Some(arboard::Clipboard::new().map_err(|e| format!("Clipboard unavailable: {e}"))?);
        }
        let result = slot.as_mut().unwrap().set().file_list(paths);
        if result.is_err() {
            // A lost display connection would fail every later copy too.
            *slot = None;
        }
        result.map_err(|e| format!("Could not copy files: {e}"))
    })
}
